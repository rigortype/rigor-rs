//! Real RBS-backed core data: parse the Ruby `core/*.rbs` set with the
//! `ruby-rbs` crate (parser only — ADR-0004), extract per-class method tables
//! (return class + arity envelope) and the super/include graph, then flatten an
//! ancestor chain so method existence is decided over the full linearization.
//!
//! The signature set is **vendored and embedded at build time** (ADR-0007): the
//! whole `core/` ⊕ the `DEFAULT_LIBRARIES` stdlib closure is copied under
//! `vendor/rbs/`, `build.rs` emits `$OUT_DIR/embedded_rbs.rs` (the
//! [`EMBEDDED_RBS`] `(path, contents)` table), and [`CoreData::load`] ingests
//! those bytes by default — no runtime filesystem dependency on a local rbs gem.
//! `RIGOR_RBS_CORE_DIR` remains an override seam (ADR-0007 / audit-R2): when set,
//! the loader reads from that directory at runtime exactly as before, for
//! out-of-band stdlib-RBS refreshes.
//!
//! Falls back to a hardcoded stub only in the degenerate case (embedded set
//! empty / override dir absent or unparsable), so the crate never panics.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ruby_rbs::node::{
    parse, AliasKind, AttributeKind, AttributeVisibility, ClassNode, InterfaceNode,
    MethodDefinitionKind, MethodDefinitionVisibility, ModuleNode, Node, SignatureNode, TypeAliasNode,
};

// The build-time-embedded RBS signature set: `EMBEDDED_RBS: &[(&str, &str)]`,
// one `(relative-path, file-contents)` entry per vendored `.rbs`, in
// deterministic sorted-by-path order (see `build.rs`). The ingest is
// order-independent for class membership, so any total order yields the same
// index; sorted is chosen for reproducibility.
include!(concat!(env!("OUT_DIR"), "/embedded_rbs.rs"));

// Issue #382: the reference host's resolvable-constant table (generated).
mod host_resolvable;
use host_resolvable::{host_class, host_resolvable_class};

// `%a{rigor:v1:conforms-to _Interface}` (issue #129, ADR-0044).
mod conformance;
mod ospath;
pub use conformance::{
    parse_conforms_to, ConformanceFinding, ConformanceKind, RBS_EXTENDED_UNRESOLVED,
    UNSATISFIED_CONFORMANCE,
};

/// The stdlib libraries loaded on top of `core/` — the reference's
/// `DEFAULT_LIBRARIES` (`Rigor::Environment::DEFAULT_LIBRARIES`). Each name maps
/// to `<RBS_ROOT>/stdlib/<lib>/0/*.rbs`. A lib whose dir is absent is skipped
/// silently (e.g. `prism` / `rbs` ship RBS with their own gems, not in the rbs
/// stdlib tree). Loading these matches the reference's default RBS universe so a
/// stdlib reopen like `class Hash ... def to_json` is in scope (no false
/// `call.undefined-method` on `h.to_json`).
pub const DEFAULT_LIBRARIES: &[&str] = &[
    "pathname", "optparse", "json", "yaml", "fileutils", "tempfile", "tmpdir",
    "stringio", "forwardable", "digest", "securerandom",
    "uri", "logger", "date",
    "pp", "delegate", "observable", "abbrev", "find", "tsort", "singleton",
    "shellwords", "benchmark", "base64", "did_you_mean",
    "monitor", "mutex_m", "timeout",
    "open3", "erb", "etc", "ipaddr", "bigdecimal", "bigdecimal-math",
    "prettyprint", "random-formatter", "time", "open-uri", "resolv",
    "csv", "pstore", "objspace", "io-console", "cgi", "cgi-escape",
    "strscan",
    "prism", "rbs",
];

/// Classes the REFERENCE loads a declaration for but whose DEFINITION it cannot
/// build **as it loads in this project's dev environment** —
/// `RBS::DefinitionBuilder#build_instance` / `#build_singleton` raise, so
/// `RbsLoader#instance_definition` / `#singleton_definition` fail-soft to `nil`
/// and the dispatcher degrades EVERY call on them to `Dynamic[Top]`. The oracle
/// is therefore silent on any method of these classes — real or misspelled — and
/// witnessing absence over rigor-rs's (buildable) copy of the same signatures is
/// a false positive by ADR-0002. Measured, not theorised: `BigMath.frobnicate(1)`
/// and `Bundler.frobnicate` both fired here while the pinned oracle stayed
/// silent (`docs/notes/20260731-bigmath-ingestion-asymmetry.md`).
///
/// **EMPTY as of the `v0.3.2` pin (2026-08-09) — and that is the mechanism
/// working, not the mechanism dying.** Upstream `v0.3.2` fixed every collision
/// this table mirrored: #299/#300/#301 rewrote
/// `data/vendored_gem_sigs/{bundler,rubygems}/` to stop re-declaring anything the
/// `rbs` gem's `sig/shims/{bundler,rubygems}.rbs` already declares, added
/// `data/vendored_gem_sigs/racc/` so `Nokogiri::CSS::Parser`'s declared
/// superclass resolves, repaired the `Gem::SourceList` dangling reference, and
/// dropped the duplicate `BigMath` declaration. `harness/unbuildable_classes.rb`
/// now reports **0 classes** against the pin, on a host that HAS the `bigdecimal`
/// gem installed (4.1.2) — i.e. the `BigMath` entry went away for a pin reason,
/// not an environment one. Twelve entries → zero; rigor-rs resumes witnessing
/// `Bundler*` / `Gem::*` / `BigMath` / `Nokogiri::CSS::Parser` receivers.
///
/// **This set is keyed to (pin × rbs version × THE HOST'S INSTALLED GEMS), not
/// to the pin alone**, because `RBS::EnvironmentLoader#add(library:)` prefers an
/// installed gem's own `sig/` over `rbs`'s `stdlib/<lib>/` copy — so *which*
/// signature files are in the room depends on what is installed. Measured A/B on
/// the `v0.3.1` pin (see the note): with the `bigdecimal` gem absent from
/// `GEM_PATH`, that reference BUILT `BigMath` and the set shrank from 12 to 11.
/// The hazard survives the table going empty: a future re-population is only
/// meaningful when derived where the gates run.
/// `harness/unbuildable_classes.rb` tags each entry's sources `[env]` / `[pin]`
/// and MUST be run where the gates run.
///
/// The failures it mirrored were all SOURCE COLLISIONS inside the reference's own
/// load set, every one involving a signature source rigor-rs deliberately does
/// NOT vendor (the `bigdecimal` gem's `sig/`, the `rbs` gem's `sig/shims/`),
/// which is why rigor-rs's index built cleanly instead and had to be blinded by
/// hand. The historical twelve and their individual causes are recorded in
/// `docs/notes/20260731-bigmath-ingestion-asymmetry.md` and
/// `docs/notes/20260809-repin-v032.md`.
///
/// **Why a table and not a derivation.** rigor-rs cannot compute this set from
/// its own tree: the colliding declaration is precisely the one it does not
/// carry. Mirroring the reference's real load set instead (vendoring the
/// `bigdecimal` and `rbs` gems' `sig/`) would drag those gems' whole class
/// surface into `knows_class` — the failure mode `PROVENANCE.md` records for the
/// `prism` supplement (8 fresh FPs). So the set is DATA, on the same footing as
/// the vendored signatures themselves, and it is regenerated from the pinned
/// oracle by `harness/unbuildable_classes.rb` (`--check` verifies this list
/// against the reference and is part of the pin-bump ritual — run it where the
/// gates run, per the environment caveat above). If upstream fixes a collision,
/// regeneration drops the entry and rigor-rs starts witnessing again — the table
/// converges rather than freezing a gap.
///
/// Names are FULLY QUALIFIED. A top-level name is applied to both the short-key
/// `classes` map and the qualified registry; a NAMESPACED name is applied to the
/// qualified registry ONLY, because the short map deliberately collapses
/// `Bundler::Definition` onto the shared leaf `"Definition"` and blanking that
/// would silence unrelated classes.
///
/// Each entry is `(name, instance_fails, singleton_fails)`. The reference builds
/// the two definitions independently and they fail independently — `Bundler` and
/// `Gem::Requirement` build their INSTANCE definition cleanly and only raise on
/// the singleton — so the two sides are tracked apart. Collapsing them into one
/// flag would still be FP-safe (more silence, never more noise) but would drop
/// instance-method witnessing the oracle actually performs.
const UNBUILDABLE_DEFINITIONS: &[(&str, bool, bool)] = &[];

/// Apply [`UNBUILDABLE_DEFINITIONS`] to a finished index: empty the affected
/// entries' method tables (so no return type, arity or overload resolves — the
/// reference's `definition == nil`) and flag them so the existence gates answer
/// "assume present ⇒ stay silent" instead of witnessing absence over an empty
/// surface. `knows_class` / `knows_toplevel_class` are deliberately UNTOUCHED:
/// the reference's `class_known?` reads `class_decls`, which the failed build
/// does not remove, so `BigMath` still resolves as a constant there and must here
/// (dropping the class instead would trade this FP for a
/// `call.unresolved-toplevel` one).
///
/// A name absent from the index is skipped silently: the set is pinned to the
/// reference, and a `sig_dirs` / plugin-free load or a future vendoring change
/// may simply not carry one of these classes.
fn mark_unbuildable_definitions(
    classes: &mut HashMap<&'static str, ClassEntry>,
    qualified: &mut HashMap<&'static str, ClassEntry>,
) {
    for &(name, instance, singleton) in UNBUILDABLE_DEFINITIONS {
        if let Some(entry) = qualified.get_mut(name) {
            blank_unbuildable(entry, instance, singleton);
        }
        // Short-key map: only for a genuinely top-level name (see the constant's
        // doc — a nested name's short key is a merge of unrelated classes).
        if !name.contains("::") {
            if let Some(entry) = classes.get_mut(name) {
                blank_unbuildable(entry, instance, singleton);
            }
        }
    }
}

/// Empty one entry's instance and/or singleton surface and flag it
/// unbuildable — see [`mark_unbuildable_definitions`].
fn blank_unbuildable(entry: &mut ClassEntry, instance: bool, singleton: bool) {
    if instance {
        entry.instance_unbuildable = true;
        entry.methods.clear();
        entry.tuple_returns.clear();
        entry.method_overloads.clear();
        entry.overloading_method_overloads.clear();
        entry.block_returns.clear();
        entry.block_free_returns.clear();
        entry.void_methods.clear();
        entry.bot_methods.clear();
        entry.aliases.clear();
    }
    if singleton {
        entry.singleton_unbuildable = true;
        entry.singleton_methods.clear();
        entry.singleton_tuple_returns.clear();
        entry.singleton_method_overloads.clear();
        entry.overloading_singleton_overloads.clear();
        entry.singleton_block_free_returns.clear();
        entry.void_singleton_methods.clear();
        entry.bot_singleton_methods.clear();
        entry.nilable_singleton_methods.clear();
        entry.singleton_aliases.clear();
    }
}

/// rigor-rs#1278: mark an alias-only definition failure. Unlike
/// [`blank_unbuildable`], the declaration tables stay intact so a rescued
/// includer or extender can import them; `*_def_nil` lets ancestor walks pass
/// through the entry (while the entry itself, at the walk's start, still
/// declines), and `*_alias_only` lets receiver-context alias resolution use
/// it for another receiver.
fn mark_alias_only(entry: &mut ClassEntry, instance: bool, singleton: bool) {
    if instance && !entry.instance_unbuildable {
        entry.instance_unbuildable = true;
        entry.instance_def_nil = true;
        entry.instance_alias_only = true;
    }
    if singleton && !entry.singleton_unbuildable {
        entry.singleton_unbuildable = true;
        entry.singleton_def_nil = true;
        entry.singleton_alias_only = true;
    }
}

/// Mark a module whose instance definition fails only on an
/// overloading-only member with no original in its own definition
/// (`InvalidOverloadMethodError`, rigor-rs#1368). Unlike [`blank_unbuildable`]
/// the declaration tables stay intact so an includer/extender that supplies an
/// original in an earlier layer can still import them; the receiver itself
/// reads `Dynamic[top]` through the unbuildable flags.
fn mark_overload_soft(entry: &mut ClassEntry) {
    entry.instance_unbuildable = true;
    entry.instance_def_nil = true;
    entry.overload_soft_instance = true;
    entry.singleton_unbuildable = true;
    entry.singleton_def_nil = true;
}

/// Whether a declaration's OWN alias edges contain a cycle of two or more
/// distinct names. RBS's `DefinitionBuilder::MethodBuilder::Methods::Sorter`
/// sorts each declaration's own methods and raises
/// `RBS::RecursiveAliasDefinitionError` for a strongly connected component of
/// size > 1; inherited names do not break the cycle because the sorter follows
/// only the declaration's own members. A one-node self-edge (`alias p p`) is a
/// singleton SCC and is not a failure by itself (it builds when `p` resolves to
/// an inherited/original method).
fn alias_cycle_over_own_edges(
    edges: impl Iterator<Item = (&'static str, &'static str)>,
) -> bool {
    let mut aliases: HashMap<&'static str, &'static str> = HashMap::new();
    for (new_name, old_name) in edges {
        aliases.entry(new_name).or_insert(old_name);
    }
    for &start in aliases.keys() {
        let mut cur = start;
        let mut steps = 0usize;
        let mut seen: HashSet<&'static str> = HashSet::from([start]);
        while let Some(&next) = aliases.get(cur) {
            steps += 1;
            if next == start {
                if steps >= 2 {
                    return true;
                }
                break;
            }
            if !seen.insert(next) {
                break;
            }
            cur = next;
        }
    }
    false
}

/// The original runtime core-RBS directory (rbs-4.0.3 gem under mise). ADR-0007
/// replaced this default with the vendored, build-time-[`EMBEDDED_RBS`] set, so
/// it is no longer on the default load path — kept only as documentation of the
/// source the vendored tree was generated from. `RIGOR_RBS_CORE_DIR` (any dir)
/// is the live override seam; this constant is not read at runtime.
#[allow(dead_code)]
const DEFAULT_CORE_DIR: &str = "/Users/megurine/.local/share/mise/installs/ruby/4.0.5/\
lib/ruby/gems/4.0.0/gems/rbs-4.0.3/core";

/// An arity envelope `(min, max)`: `min` is the smallest required-positional
/// count across overloads; `max` is `None` (variadic) when any overload takes a
/// positional rest, else the largest required+optional count.
type Arity = (usize, Option<usize>);

/// An arity envelope that may be UNMODELLED — the reference's `arity_eligible?`
/// gate (`analysis/check_rules.rb`), ported.
///
/// `compute_arity_envelope` there returns nil — no arity check at all, in either
/// direction — as soon as ANY overload of the method declares a required keyword
/// or a trailing positional, or is an `UntypedFunction` (`(?) -> untyped`, which
/// exposes no arity accessors). The stated reason is that the rule's own
/// plain-positional pre-check cannot see a required keyword the caller must
/// pass, so the positional envelope alone is not a safe thing to fire on.
///
/// This is not a corner: 507 of the 11,115 methods in the oracle's configless
/// universe are ineligible, and four of them are `Kernel`'s numeric conversion
/// functions (`Integer` / `Float` / `Rational` / `Complex`, each carrying an
/// `(…, exception: bool) -> …` overload). rigor-rs used to compute the
/// positional envelope for those regardless and fired
/// `call.wrong-arity` where the oracle is silent — a measured ADR-0002 false
/// positive. Their keyword-free siblings (`Array` / `Hash` / `String`) stay
/// eligible and keep firing, which is what makes the gate per-method rather than
/// a retreat from the family.
type ArityEnvelope = Option<Arity>;

/// A method's flat slot: `(return, arity envelope, flag)`. The flag is the
/// nilable bit on the instance side and `ret_instance` on the singleton
/// side.
type MethodSlot = (Option<&'static str>, ArityEnvelope, bool);

/// Which table a resolved instance method lives in (rigor-rs#1302): the
/// short-key class map, the qualified registry, or a flattened interface's
/// signature table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodTable {
    Short,
    Qualified,
    Interface,
}

/// The direct, alias-resolved target of an instance-method lookup: the table
/// and entry that actually stores the method definition, the direct method
/// name (never an alias), and whether at least one `alias` hop was followed.
#[derive(Clone, Copy)]
struct ResolvedMethod {
    table: MethodTable,
    owner: &'static str,
    method: &'static str,
    via_alias: bool,
}

impl ResolvedMethod {
    fn as_alias(self) -> Self {
        Self {
            via_alias: true,
            ..self
        }
    }
}

/// One import step in RBS's `build_singleton0` / `define_instance` order
/// (rigor-rs#1360). The layers of a class's singleton definition are collected
/// CHRONOLOGICALLY: superclass layers first, then each class's `extend`ed
/// modules in written order, then the class's own singleton members; within an
/// extended module, its `include`d modules, interfaces, own instance members,
/// then `prepend`ed modules. Later layers overwrite earlier ones, so lookup
/// walks the list in reverse — and an alias resolves its original against its
/// OWN layer plus the layers BEFORE it, exactly as RBS binds it at import time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingletonLayerKind {
    /// `def self.x` / `attr_* self.x` / singleton `alias self.y self.x`.
    SingletonOwn,
    /// A module's instance definition folded in by `extend` (or `include` /
    /// `prepend` inside such a module): own instance members and aliases.
    InstanceOwn,
    /// A flattened interface's methods (included or self-type interface).
    Interface,
}

#[derive(Clone)]
struct SingletonLayer {
    entry: &'static str,
    kind: SingletonLayerKind,
    /// Module type-parameter bindings from the enclosing `extend`/`include`
    /// application (`extend M[Integer]` ⇒ `T -> Integer`). Applied to this
    /// layer's method signatures on lookup.
    subst: Vec<(&'static str, RetainedParamType)>,
}

/// The direct, alias-resolved method target on a qualified singleton surface.
#[derive(Clone)]
struct SingletonTarget {
    entry: &'static str,
    method: &'static str,
    kind: SingletonLayerKind,
    subst: Vec<(&'static str, RetainedParamType)>,
}

/// The effective method definition accumulated across the singleton layer
/// walk (rigor-rs#1368). `overloads` carries the substituted overload list;
/// `continued` is true when the final declaration was overloading-ONLY, so
/// its RBS `defs` are the prepended own overloads plus the previously-imported
/// definition's defs (rather than the declaring layer's single-layer slot).
#[derive(Clone)]
struct SingletonMethodState {
    target: SingletonTarget,
    overloads: Vec<OverloadSignature>,
    continued: bool,
}

/// Outcome of resolving one singleton method through the chronological
/// layers. `Invalid` is the reference's `InvalidOverloadMethodError` (an
/// overloading-only layer with nothing before it to continue).
enum SingletonStateOutcome {
    Found(SingletonMethodState),
    Absent,
    Invalid,
}

/// The effective instance method definition accumulated across the instance
/// layer walk (rigor-rs#1368).
#[derive(Clone)]
struct InstanceMethodState {
    overloads: Vec<OverloadSignature>,
}

enum InstanceStateOutcome {
    Found(InstanceMethodState),
    Absent,
    Invalid,
}

/// Cycle guards for one resolution walk: `aliases` tracks `(table, entry,
/// alias name)` pairs currently being resolved; `full` tracks `(table, key)`
/// full-instance-definition walks (so a module self-type cycle terminates).
#[derive(Default)]
struct ResolveVisits {
    aliases: Vec<(MethodTable, &'static str, &'static str)>,
    full: Vec<(MethodTable, &'static str)>,
}

/// rigor-rs#658 — the shared [`CoreData::ancestors`] answer: the resolved
/// chain plus its `complete` flag, `Arc`'d so a memo hit hands back a cheap
/// clone of the pointer's contents.
type AncestorChain = Arc<(Vec<&'static str>, bool)>;

/// rigor-rs#658 — the per-`method` answers a class's [`CoreData::method_memo`]
/// entry carries. Every value is `Copy` or an interned `&'static` borrow into
/// `classes`, so a hit borrows nothing from the map.
#[derive(Default)]
struct MethodMemo {
    /// `lookup_on_chain(ancestors(class), method)` — the shared walk of
    /// [`CoreData::method_return`] and [`CoreData::method_return_nilable`].
    lookup: HashMap<Box<str>, Option<MethodSlot>>,
    /// [`CoreData::method_return_block_free`]'s answer.
    block_free: HashMap<Box<str>, Option<&'static str>>,
}

/// rigor-rs#482 — one declaration's overloading reopens and the originals it
/// brings for keys an earlier reopen left pending, taken out of the entry
/// before the first-write-wins merge and folded in after it.
struct OverloadMerge {
    /// `(name, singleton?, reopen slot, reopen void?)`.
    reopens: Vec<(&'static str, bool, MethodSlot, bool, bool)>,
    /// `(name, singleton?, original slot, original void?, original bot?,
    /// original private?)` for a key the target slot holds only a reopen
    /// for.
    late: Vec<(&'static str, bool, MethodSlot, bool, bool, bool)>,
}

impl OverloadMerge {
    fn take(slot: Option<&ClassEntry>, entry: &mut ClassEntry) -> Self {
        let mut reopens = Vec::new();
        for (k, v, void, bot) in std::mem::take(&mut entry.overloading_methods) {
            reopens.push((k, false, v, void, bot));
        }
        for (k, v, void, bot) in std::mem::take(&mut entry.overloading_singletons) {
            reopens.push((k, true, v, void, bot));
        }
        let mut late = Vec::new();
        if let Some(slot) = slot {
            for &(k, single) in slot.overload_pending.keys() {
                let (map, voids, bots) = if single {
                    (
                        &entry.singleton_methods,
                        &entry.void_singleton_methods,
                        &entry.bot_singleton_methods,
                    )
                } else {
                    (&entry.methods, &entry.void_methods, &entry.bot_methods)
                };
                if let Some(&v) = map.get(k) {
                    let private = !single && entry.private_methods.contains(k);
                    late.push((k, single, v, voids.contains(k), bots.contains(k), private));
                }
            }
        }
        Self { reopens, late }
    }

    /// Drop the side slots the flat slot alone cannot pick between once a
    /// reopen's overloads join a method's: its tuple, block and block-free
    /// returns (and `void` / `bot` unless both sides carry the flag).
    fn clear_side_slots(
        slot: &mut ClassEntry,
        k: &'static str,
        single: bool,
        void: bool,
        bot: bool,
    ) {
        if single {
            slot.singleton_tuple_returns.remove(k);
            slot.singleton_block_free_returns.remove(k);
            if !void {
                slot.void_singleton_methods.remove(k);
            }
            if !bot {
                slot.bot_singleton_methods.remove(k);
            }
        } else {
            slot.tuple_returns.remove(k);
            slot.block_returns.remove(k);
            slot.block_free_returns.remove(k);
            if !void {
                slot.void_methods.remove(k);
            }
            if !bot {
                slot.bot_methods.remove(k);
            }
        }
    }

    fn apply(self, slot: &mut ClassEntry) {
        for (k, single, orig, orig_void, orig_bot, private) in self.late {
            let Some((reopen_void, reopen_bot)) = slot.overload_pending.remove(&(k, single))
            else {
                continue;
            };
            let map = if single { &mut slot.singleton_methods } else { &mut slot.methods };
            let Some(&reopen) = map.get(k) else { continue };
            map.insert(k, combine_overloading(orig, reopen));
            Self::clear_side_slots(
                slot,
                k,
                single,
                orig_void && reopen_void,
                orig_bot && reopen_bot,
            );
            if orig_void && reopen_void {
                if single {
                    slot.void_singleton_methods.insert(k);
                } else {
                    slot.void_methods.insert(k);
                }
            }
            if orig_bot && reopen_bot {
                if single {
                    slot.bot_singleton_methods.insert(k);
                } else {
                    slot.bot_methods.insert(k);
                }
            }
            if private {
                slot.private_methods.insert(k);
            }
        }
        for (k, single, reopen, reopen_void, reopen_bot) in self.reopens {
            let has_other = if single {
                slot.singleton_attr_methods.contains(k) || slot.singleton_aliases.contains_key(k)
            } else {
                slot.attr_methods.contains(k) || slot.aliases.contains_key(k)
            };
            let map = if single { &mut slot.singleton_methods } else { &mut slot.methods };
            match map.get(k).copied() {
                Some(prev) => {
                    map.insert(k, combine_overloading(prev, reopen));
                    match slot.overload_pending.get_mut(&(k, single)) {
                        // A second reopen over a still-missing original.
                        Some(pv) => {
                            pv.0 &= reopen_void;
                            pv.1 &= reopen_bot;
                        }
                        None => Self::clear_side_slots(
                            slot,
                            k,
                            single,
                            reopen_void,
                            reopen_bot,
                        ),
                    }
                }
                // An attribute or alias original: existence only.
                None if has_other => {
                    map.insert(k, (None, None, false));
                }
                // No original yet: the reopen alone, pending the original
                // (or, after the project phase, an unbuildable class).
                None => {
                    map.insert(k, reopen);
                    slot
                        .overload_pending
                        .insert((k, single), (reopen_void, reopen_bot));
                }
            }
        }
    }
}

/// rigor-rs#482 — the flat slot of a method an overloading reopen (`def m:
/// <reopen overloads> | ...`) extends: RBS prepends the reopen's overloads
/// to the original's. The arity envelope is the union (an ineligible side
/// makes the whole method ineligible, the reference's `arity_eligible?`);
/// the return survives only when both sides agree on it and its flag. The
/// reference picks the overload by the call's arguments, which the flat
/// slot cannot, so a disagreement declines to `None` (`Dynamic`).
fn combine_overloading(original: MethodSlot, reopen: MethodSlot) -> MethodSlot {
    let arity = match (original.1, reopen.1) {
        (Some((lo_a, hi_a)), Some((lo_b, hi_b))) => Some((
            lo_a.min(lo_b),
            match (hi_a, hi_b) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            },
        )),
        _ => None,
    };
    if original.0.is_some() && original.0 == reopen.0 && original.2 == reopen.2 {
        (original.0, arity, original.2)
    } else {
        (None, arity, false)
    }
}

/// The subtyping relation of two class names, mirroring the reference's
/// `class_ordering` result atoms (`:equal` / `:subclass` / `:superclass` /
/// `:disjoint` / `:unknown`). See [`CoreData::class_ordering`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassOrdering {
    /// The two names denote the same class.
    Equal,
    /// `lhs` is a proper descendant of `rhs` (its ancestry includes `rhs`).
    Subclass,
    /// `lhs` is a proper ancestor of `rhs` (`rhs`'s ancestry includes `lhs`).
    Superclass,
    /// Neither is an ancestor of the other (both chains fully known).
    Disjoint,
    /// The relation cannot be proven (an unloaded class or an incomplete chain).
    Unknown,
}

/// A one-level structural tag for a single RBS parameter type — the ATM
/// shared-substrate leaf (Slice 1, retention only). Each variant keeps just
/// enough shape for a later argument-compatibility walk (Slice 2) and message
/// labels (Slice 3) WITHOUT retaining the full type AST: the named kinds keep
/// their type arguments (`Range[int]` ⇒ `ClassInstance("Range", [Alias("int",
/// [])])`) so the witness label can reproduce the reference's
/// `param.type.to_s` generic rendering (`Range[::int]` — issue #304), while the
/// genuinely-structural wrappers — `Union`, `Optional`, `Tuple` — recurse into
/// their members. Everything else collapses to [`Other`](Self::Other), whose
/// `String` is the exact WRITTEN form of the type (sliced from the RBS source)
/// so a diagnostic can quote it verbatim later. The acceptance walks consult
/// only the head name (a concrete argument class cannot satisfy or refute on
/// the args), so retained args are label/data only.
///
/// The interned names ride `&'static str` (the file-wide interning discipline);
/// the `Other` leaf is an owned `String` because its vocabulary is unbounded.
/// This type is RETAINED but read by NO consumer in Slice 1 — the accessors
/// ([`CoreData::method_overloads`], [`CoreData::resolve_type_alias`],
/// [`CoreData::interface_methods`]) exist and are unit-tested, but nothing wires
/// them into a rule yet (the slice is output-inert by contract).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetainedParamType {
    /// A concrete class instance: `Integer`, `String`,
    /// `Array[Integer]` ⇒ `ClassInstance("Array", [ClassInstance("Integer", [])])`.
    ClassInstance(&'static str, Vec<RetainedParamType>),
    /// A reference to a `type` alias (RBS lowercase alias, e.g. the `string` in
    /// `(string) -> void`; a generic alias keeps its args: `range[int]` ⇒
    /// `Alias("range", [Alias("int", [])])`). NOT expanded here — Slice 2 owns
    /// bounded expansion via [`CoreData::resolve_type_alias`].
    Alias(&'static str, Vec<RetainedParamType>),
    /// A reference to an `interface` (RBS `_`-prefixed, e.g. `_ToStr`; a generic
    /// interface keeps its args: `_Each[E]`). The required method-name set is
    /// retained separately in [`CoreData::interface_methods`].
    Interface(&'static str, Vec<RetainedParamType>),
    /// A bare type variable (`E`, `I`). Method-level BOUNDS are not folded at
    /// retention: the reference substitutes them only in the multi-overload
    /// channel (`resolve_param_bounds`, `check_rules.rb`), so consumers
    /// substitute via [`RetainedParamType::substitute_vars`] against
    /// [`OverloadSignature::type_param_bounds`].
    Variable(&'static str),
    /// A union `A | B | ...` — each member retained one level deep.
    Union(Vec<RetainedParamType>),
    /// An optional `T?` — the inner type retained one level deep.
    Optional(Box<RetainedParamType>),
    /// An intersection `A & B & ...` — each member retained one level deep
    /// (rigor-rs#1343: the reference's `translate_intersection` reads its
    /// first static-evidence member, so an alias RHS must keep the members
    /// apart instead of collapsing the whole shape to verbatim `Other` text).
    Intersection(Vec<RetainedParamType>),
    /// A fixed tuple `[A, B]` — element-wise so a generic argument such as
    /// `Hash[[K, V], Integer]` renders faithfully; semantically conservative
    /// like `Other` (the acceptance walks admit it).
    Tuple(Vec<RetainedParamType>),
    /// RBS `bool` (`true | false`, rigor-rs#812).
    Bool,
    /// RBS `singleton(C)` — the class object of `C` (rigor-rs#812).
    Singleton(&'static str),
    /// RBS record `{ a: T, ?b: U }` — a closed symbol-keyed `HashShape`
    /// (rigor-rs#812). Each entry is `(key, value, optional)`.
    Record(Vec<(rigor_types::ShapeKey, RetainedParamType, bool)>),
    /// RBS proc type `^(...) -> T`; the string is the verbatim written form for
    /// label rendering. The reference translator maps it to `Nominal[Proc]`
    /// (rigor-rs#812).
    Proc(String),
    /// A literal type argument substituted into a generic alias (rigor-rs#1372).
    Literal(rigor_types::Scalar),
    /// Any other type shape (base types `nil`/`untyped`/`void`/`self`,
    /// literals, …). The `String` is the verbatim written form sliced from
    /// the RBS source.
    Other(String),
}

impl RetainedParamType {
    /// Substitute the method-level bounded type parameters — the reference's
    /// `resolve_param_bounds` (`check_rules.rb`), which the reference applies
    /// ONLY when collecting the multi-overload parameter set (the
    /// single-overload channel walks the raw `param.type`, where a bare
    /// variable admits `nil` and translates to `untyped` — so it never fires).
    /// Recurses through every retained wrapper and the named kinds' type
    /// arguments; an `Other` leaf is opaque and carried verbatim.
    pub fn substitute_vars(&self, subst: &[(&'static str, RetainedParamType)]) -> RetainedParamType {
        match self {
            RetainedParamType::Variable(name) => subst
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, bound)| bound.clone())
                .unwrap_or_else(|| self.clone()),
            RetainedParamType::ClassInstance(name, args)
            | RetainedParamType::Alias(name, args)
            | RetainedParamType::Interface(name, args) => {
                let args = args.iter().map(|a| a.substitute_vars(subst)).collect();
                match self {
                    RetainedParamType::ClassInstance(..) => {
                        RetainedParamType::ClassInstance(name, args)
                    }
                    RetainedParamType::Alias(..) => RetainedParamType::Alias(name, args),
                    _ => RetainedParamType::Interface(name, args),
                }
            }
            RetainedParamType::Union(members)
            | RetainedParamType::Intersection(members)
            | RetainedParamType::Tuple(members) => {
                let members = members
                    .iter()
                    .map(|m| m.substitute_vars(subst))
                    .collect();
                match self {
                    RetainedParamType::Union(_) => RetainedParamType::Union(members),
                    RetainedParamType::Intersection(_) => {
                        RetainedParamType::Intersection(members)
                    }
                    _ => RetainedParamType::Tuple(members),
                }
            }
            RetainedParamType::Optional(inner) => {
                RetainedParamType::Optional(Box::new(inner.substitute_vars(subst)))
            }
            RetainedParamType::Record(fields) => RetainedParamType::Record(
                fields
                    .iter()
                    .map(|(k, t, opt)| (k.clone(), t.substitute_vars(subst), *opt))
                    .collect(),
            ),
            RetainedParamType::Bool
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Proc(_)
            | RetainedParamType::Other(_)
            | RetainedParamType::Literal(_) => self.clone(),
        }
    }
}

/// A structured RBS **return** descriptor — the richer carrier the flat
/// `Option<&'static str>` return path structurally cannot hold.
///
/// [`method_signature`]'s return slot is a single class name, so a `-> [ Integer,
/// Process::Status ]` collapses to `None` (⇒ `Dynamic[top]`) and the per-position
/// precision is lost. This descriptor is the rigor-rs analogue of the reference's
/// `RbsTypeTranslator` (`rbs_type_translator.rb`), restricted to the two shapes a
/// rigor-rs `Type` can carry losslessly today:
///
/// | RBS | reference | here |
/// | --- | --- | --- |
/// | `ClassInstance` (`String`, `Array[X]`, `Process::Status`) | `nominal_of` | [`Class`](Self::Class) |
/// | `Tuple` (`[A, B]`) | `tuple_of` | [`Tuple`](Self::Tuple) (recursive) |
/// | everything else (union / optional / literal / interface / variable / `untyped` / `void` / …) | its precise carrier | [`Unknown`](Self::Unknown) |
///
/// [`Unknown`](Self::Unknown) is deliberately the reference's `untyped`
/// (`Dynamic[top]`) degrade rather than a decline: the reference's translator is
/// total, so an element it models more precisely than we can (`String?` ⇒
/// `String | nil`) must not delete the SIBLING elements' precision. A
/// `Dynamic[top]` slot is silent in every rule, so the deviation only ever loses
/// recall (never a false positive).
///
/// A [`Class`](Self::Class) name is the name as WRITTEN in the RBS reference —
/// namespace path plus leaf (`Process::Status`), matching the key shape of the
/// ADR-0042 qualified registry — with type arguments dropped (`Array[Integer]` ⇒
/// `Class("Array")`), the same one-level discipline [`RetainedParamType`] and the
/// flat return path already use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RbsReturnShape {
    /// A concrete class instance, type arguments dropped, named as written
    /// (`Integer`, `Process::Status`).
    Class(&'static str),
    /// An RBS tuple `[A, B]`, elements in declaration order.
    Tuple(Vec<RbsReturnShape>),
    /// A shape this descriptor does not model — the `Dynamic[top]` degrade.
    Unknown,
}

impl RbsReturnShape {
    /// Every [`Class`](Self::Class) name reachable in this shape (including
    /// nested tuples), appended to `out`. Feeds the id-registration sweep that
    /// gives an RBS-only element class (`Process::Status`) a registry identity.
    fn collect_class_names(&self, out: &mut Vec<&'static str>) {
        match self {
            RbsReturnShape::Class(name) => out.push(name),
            RbsReturnShape::Tuple(elems) => {
                for e in elems {
                    e.collect_class_names(out);
                }
            }
            RbsReturnShape::Unknown => {}
        }
    }
}

/// A concrete, non-nilable RBS instance return that rigor-rs#1241 answers
/// where the project body must not. `Class` is a resolved class name (type
/// arguments dropped, like the flat return slot); `Literal` is an RBS literal
/// type (`true` / `false` / an integer / a string / a symbol); `Bool` is the
/// `bool` base type (`true | false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RbsConcreteReturn {
    Class(&'static str),
    Literal(rigor_types::Scalar),
    Bool,
    /// A non-nilable return the port cannot intern as a nominal (`Time`,
    /// `Comparable`, `Method`, `Enumerator[...]`, a tuple/record/proc/singleton
    /// shape, an alias, or agreeing truthy overloads), but whose truthiness the
    /// RBS shape proves: always truthy (rigor-rs#1258).
    Truthy,
    /// A return whose RBS shape proves every inhabitant falsey (`nil`, or
    /// agreeing `nil`/`false` overloads) without an internable literal
    /// (rigor-rs#1258).
    Falsey,
    /// A truthy return whose RBS shape includes a member class whose
    /// definition failed to build. Truthiness still narrows, but dispatch
    /// (such as `nil?`) on the member reads `Dynamic[top]` on the reference
    /// (rigor-rs#1378).
    TruthyWithFailedClass,
    /// The falsey twin of [`Self::TruthyWithFailedClass`].
    FalseyWithFailedClass,
    /// A return whose selected overload(s) all carry `%a{implicitly-returns-nil}`:
    /// the inner answer is the dispatch type, but its nil-freeness is
    /// optimistic and must not prove a branch (the reference `OptimisticOrigin`).
    Optimistic(Box<RbsConcreteReturn>),
}

impl RbsConcreteReturn {
    fn optimistic(self, optimistic: bool) -> Self {
        if optimistic {
            RbsConcreteReturn::Optimistic(Box::new(self))
        } else {
            self
        }
    }
}

/// rigor-rs#878 — the retained declared type of an RBS **constant
/// declaration** (`Float::NAN: Float`, `ARGV: Array[String]`,
/// `ENV: RBS::Unnamed::ENVClass`) — the rigor-rs analogue of the RBS
/// `RBS::Types::*` the reference's `translate_constant_decl` feeds
/// `RbsTypeTranslator` (`environment/rbs_loader.rb`). The tree is one level
/// deeper than [`RbsReturnShape`]: the translator answers for every shape a
/// constant's type can take, so each variant mirrors the translator arm it
/// feeds — `ClassInstance` keeps its type ARGUMENTS (`Array[String]` ⇒
/// `Nominal["Array", [Nominal["String"]]]`), `Literal` keeps its scalar
/// (`Errno::NOERROR::Errno` ⇒ `Constant[0]`), `Record` keeps its fields,
/// `Intersection` its members, and `Proc`/`Nil`/`Bool`/`Optional`/`Union`/
/// `Alias`/`ClassSingleton` map to the translator's dedicated arms.
///
/// [`Unknown`](Self::Unknown) is deliberately NOT the reference's `untyped`
/// degrade but a DECLINE: the translator answers `Dynamic[top]` for shapes it
/// cannot pin, and `translate_constant_decl` hands back the non-Bot answer —
/// so the constant's type is `Dynamic[top]` either way, and declining the
/// lookup yields the identical silent outcome while keeping the table from
/// minting a misleading carrier. A `Variable` / `self` / `instance` /
/// interface leaf — shapes whose translation reads a context a constant
/// declaration never has — lands here too.
///
/// [`collect_class_names`](Self::collect_class_names) feeds the registry
/// sweep that gives an RBS-only decl class (`RBS::Unnamed::ENVClass`,
/// `Gem::Requirement`) a `ClassId`, so the interned `Nominal`/`Singleton`
/// round-trips to its display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RbsConstantShape {
    /// A concrete class instance with retained args: `Float`,
    /// `Array[String]` ⇒ `ClassInstance("Array", [ClassInstance("String", [])])`.
    /// The name is the env-RESOLVED spelling (no `::` marker), matching the
    /// qualified-registry key convention.
    ClassInstance(&'static str, Vec<RbsConstantShape>),
    /// `singleton(Foo)` — the class OBJECT itself (`Type::Singleton`).
    ClassSingleton(&'static str),
    /// An RBS literal `0`, `"s"`, `:sym`, `true`/`false` ⇒ `Constant[scalar]`.
    Literal(rigor_types::Scalar),
    /// `^() -> void` and every other proc shape ⇒ `Nominal[Proc]` (the
    /// reference's `translate_proc_nominal`).
    Proc,
    /// `nil` ⇒ `Constant[nil]`.
    Nil,
    /// `bool` ⇒ the `true | false` union (the reference's `BOOL_UNION`).
    Bool,
    /// `T?` ⇒ `union(T, Constant[nil])`.
    Optional(Box<RbsConstantShape>),
    /// `A | B | ...` ⇒ the memberwise union.
    Union(Vec<RbsConstantShape>),
    /// `[A, B]` ⇒ `Type::Tuple`.
    Tuple(Vec<RbsConstantShape>),
    /// `{ mode: Integer, ?encoding: Encoding }` ⇒ a closed `HashShape` —
    /// `(key, type, optional)` triples in declaration order.
    Record(Vec<(&'static str, RbsConstantShape, bool)>),
    /// `A & B` ⇒ the translator's "first member carrying static evidence"
    /// arm — the first member that is not `Top` or `Untyped`/`Dynamic`.
    Intersection(Vec<RbsConstantShape>),
    /// A `type` alias reference, retained UNEXPANDED (the reference expands
    /// through the loader with an 8-deep budget); the infer side resolves it
    /// through `resolve_type_alias` / `type_alias_params`.
    Alias(&'static str, Vec<RbsConstantShape>),
    /// An RBS type variable (`T` in a generic class/method return). The
    /// reference substitutes the receiver's type arguments (class variables)
    /// or the call's argument types (method variables) before translating;
    /// unbound, it degrades to `Dynamic[top]`.
    Variable(&'static str),
    /// RBS `self`: the receiver's own type. Context-dependent; truthiness is
    /// the receiver's (a project instance / class object is truthy).
    SelfType,
    /// RBS `instance`: an instance of the receiver's class (also truthy).
    InstanceType,
    /// RBS `top` / `void` — `Type::Top`. Distinct from [`Unknown`](Self::Unknown)
    /// (`untyped` ⇒ `Dynamic[top]`) because `Combinator.union` absorbs every
    /// member into `Top`, while a union with `untyped` stays a `Union` and
    /// carries static evidence with unknown truthiness (rigor-rs#1343).
    Top,
    /// RBS `bot` — `Type::Bot`. Carries static evidence (an intersection stops
    /// here) with unknown truthiness, and is dropped from a union.
    Bot,
    /// Any other shape (`untyped`, `class`, a variable, an interface) — the
    /// `Dynamic[top]` decline arm; see the enum doc.
    Unknown,
}

/// The reference translator's static-evidence outcome for one RBS shape,
/// collapsed to what truthiness reads (`RbsTypeTranslator.translate_in`):
/// whether the translated type is a static carrier, and if so whether its
/// Ruby truthiness is known. `Top` stays distinct from `Untyped` (`Dynamic`)
/// because `Combinator.union` absorbs everything into `Top`, while a union
/// with `Dynamic` remains a `Union` and therefore carries static evidence
/// with unknown truthiness (rigor-rs#1343).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RbsEvidence {
    /// Translates to `Top` (`top`/`void`): no static evidence; a union
    /// containing it collapses to `Top`.
    Top,
    /// Translates to `Dynamic[top]` (`untyped`, `class`, an unbound variable,
    /// an interface): no static evidence; a union with a static member stays a
    /// `Union` and is evidence with unknown truthiness.
    Untyped,
    /// Translates to `Bot`: static evidence (an intersection stops here) with
    /// unknown truthiness; a union drops it.
    Bot,
    /// Translates to a static carrier; `Some(b)` is known truthiness, `None`
    /// unknown (`bool`, a mixed union, ...).
    Static(Option<bool>),
    /// A static carrier whose shape includes a failed CLASS member. The
    /// reference still narrows its truthiness, but a method dispatch on that
    /// member reads `Dynamic[top]`; a failed module instead answers through
    /// its `Object` fallback (rigor-rs#1378).
    StaticFailedClass(Option<bool>),
}

/// The reference translator's answer for one RBS shape when read for an
/// exact [`RbsConcreteReturn`] carrier. `Concrete` is a shape the port can
/// intern losslessly; `Bot`/`Top`/`Dynamic` mirror the translator's
/// intersection skip rules; `Unsupported` is a static carrier this descriptor
/// cannot name (`Union` of distinct types, tuple, proc, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
enum RbsConcreteShape {
    Concrete(RbsConcreteReturn),
    Bot,
    Top,
    Dynamic,
    Unsupported,
}

impl RbsConcreteShape {
    /// `Combinator.union`: `Top` absorbs, `Bot` drops, and the union is a
    /// concrete carrier only when every surviving member is the same one.
    fn union_of(members: impl IntoIterator<Item = RbsConcreteShape>) -> RbsConcreteShape {
        let members: Vec<RbsConcreteShape> = members.into_iter().collect();
        if members.iter().any(|m| matches!(m, RbsConcreteShape::Top)) {
            return RbsConcreteShape::Top;
        }
        let members: Vec<RbsConcreteShape> = members
            .into_iter()
            .filter(|m| !matches!(m, RbsConcreteShape::Bot))
            .collect();
        if members.is_empty() {
            return RbsConcreteShape::Bot;
        }
        let mut agreed: Option<RbsConcreteReturn> = None;
        for member in members {
            match member {
                RbsConcreteShape::Concrete(ret) => match &agreed {
                    Some(prev) if *prev != ret => return RbsConcreteShape::Unsupported,
                    Some(_) => {}
                    None => agreed = Some(ret),
                },
                RbsConcreteShape::Bot | RbsConcreteShape::Top => unreachable!(),
                RbsConcreteShape::Dynamic | RbsConcreteShape::Unsupported => {
                    return RbsConcreteShape::Unsupported;
                }
            }
        }
        agreed
            .map(RbsConcreteShape::Concrete)
            .unwrap_or(RbsConcreteShape::Bot)
    }

    /// `translate_intersection`: the first member that is neither `Top` nor
    /// `Dynamic` (`Bot` qualifies; an unsupported static carrier stops it).
    fn intersection_of(
        members: impl IntoIterator<Item = RbsConcreteShape>,
    ) -> RbsConcreteShape {
        members
            .into_iter()
            .find(|m| !matches!(m, RbsConcreteShape::Top | RbsConcreteShape::Dynamic))
            .unwrap_or(RbsConcreteShape::Dynamic)
    }
}

impl RbsEvidence {
    /// `RbsTypeTranslator.translate_union` / `Combinator.union`: `Top`
    /// absorbs, `Bot` is dropped, a lone `Untyped` collapses to `Dynamic[top]`,
    /// and any remaining multi-member union is static evidence whose
    /// truthiness is known only when every member agrees.
    fn union_of(members: impl IntoIterator<Item = RbsEvidence>) -> RbsEvidence {
        let members: Vec<RbsEvidence> = members.into_iter().collect();
        if members.iter().any(|m| matches!(m, RbsEvidence::Top)) {
            return RbsEvidence::Top;
        }
        let members: Vec<RbsEvidence> = members
            .into_iter()
            .filter(|m| !matches!(m, RbsEvidence::Bot))
            .collect();
        if members.is_empty() {
            return RbsEvidence::Bot;
        }
        if members
            .iter()
            .all(|m| matches!(m, RbsEvidence::Untyped))
        {
            return RbsEvidence::Untyped;
        }
        let mut truth: Option<bool> = None;
        let mut unknown = false;
        let mut failed_class = false;
        for member in members {
            let member_truth = match member {
                RbsEvidence::Untyped => {
                    unknown = true;
                    continue;
                }
                RbsEvidence::Static(truth) => truth,
                RbsEvidence::StaticFailedClass(truth) => {
                    failed_class = true;
                    truth
                }
                RbsEvidence::Top | RbsEvidence::Bot => unreachable!(),
            };
            match member_truth {
                None => unknown = true,
                Some(b) => match truth {
                    Some(prev) if prev != b => unknown = true,
                    _ => truth = Some(b),
                },
            }
        }
        let truth = if unknown { None } else { truth };
        if failed_class {
            RbsEvidence::StaticFailedClass(truth)
        } else {
            RbsEvidence::Static(truth)
        }
    }

    /// `RbsTypeTranslator.translate_intersection`: the first member that is
    /// neither `Top` nor `Dynamic[top]` (`Bot` qualifies); no informative
    /// member degrades to `Dynamic[top]`.
    fn intersection_of(members: impl IntoIterator<Item = RbsEvidence>) -> RbsEvidence {
        members
            .into_iter()
            .find(|m| !matches!(m, RbsEvidence::Top | RbsEvidence::Untyped))
            .unwrap_or(RbsEvidence::Untyped)
    }

    fn truthiness(self) -> Option<bool> {
        match self {
            RbsEvidence::Static(truth) | RbsEvidence::StaticFailedClass(truth) => truth,
            RbsEvidence::Top | RbsEvidence::Untyped | RbsEvidence::Bot => None,
        }
    }

    fn failed_class(self) -> bool {
        matches!(self, RbsEvidence::StaticFailedClass(_))
    }
}

impl RbsConstantShape {
    /// `Combinator.union` over retained shapes: flatten nested unions, absorb
    /// into `Top`, drop `Bot`, and deduplicate (rigor-rs#1372).
    pub fn union_of(members: impl IntoIterator<Item = RbsConstantShape>) -> RbsConstantShape {
        let mut flat = Vec::new();
        for member in members {
            match member {
                RbsConstantShape::Union(items) => flat.extend(items),
                other => flat.push(other),
            }
        }
        if flat.iter().any(|m| matches!(m, RbsConstantShape::Top)) {
            return RbsConstantShape::Top;
        }
        let mut out: Vec<RbsConstantShape> = Vec::new();
        for member in flat {
            if matches!(member, RbsConstantShape::Bot) || out.contains(&member) {
                continue;
            }
            out.push(member);
        }
        match out.len() {
            0 => RbsConstantShape::Bot,
            1 => out.pop().unwrap_or(RbsConstantShape::Bot),
            _ => RbsConstantShape::Union(out),
        }
    }

    /// Every class name this shape can mint a `Nominal`/`Singleton` for
    /// (`ClassInstance`, `ClassSingleton`, `Proc` ⇒ `"Proc"`), recursively.
    /// Feeds the Pass-2d registry sweep so `Float::NAN`'s `Float` arg,
    /// `ENV`'s `RBS::Unnamed::ENVClass` or a decl's tuple elements get a
    /// `ClassId` even when no analyzed source names them.
    pub fn collect_class_names(&self, out: &mut Vec<&'static str>) {
        match self {
            RbsConstantShape::ClassInstance(name, args) => {
                out.push(name);
                for a in args {
                    a.collect_class_names(out);
                }
            }
            RbsConstantShape::ClassSingleton(name) => out.push(name),
            RbsConstantShape::Proc => out.push("Proc"),
            RbsConstantShape::Tuple(members)
            | RbsConstantShape::Union(members)
            | RbsConstantShape::Intersection(members) => {
                for m in members {
                    m.collect_class_names(out);
                }
            }
            RbsConstantShape::Optional(inner) => inner.collect_class_names(out),
            RbsConstantShape::Record(fields) => {
                for (_, ty, _) in fields {
                    ty.collect_class_names(out);
                }
            }
            RbsConstantShape::Alias(_, args) => {
                for a in args {
                    a.collect_class_names(out);
                }
            }
            RbsConstantShape::Variable(_)
            | RbsConstantShape::Literal(_)
            | RbsConstantShape::Nil
            | RbsConstantShape::Bool
            | RbsConstantShape::SelfType
            | RbsConstantShape::InstanceType
            | RbsConstantShape::Top
            | RbsConstantShape::Bot
            | RbsConstantShape::Unknown => {}
        }
    }
}

/// One RBS overload's positional-parameter shape, retained per-overload (NOT
/// merged into the arity envelope). The ATM substrate (Slice 1) keeps every
/// overload separately — `Integer#+` has four, one per numeric operand type —
/// where the existing [`Arity`] path collapses them to a single `(min, max)`
/// envelope. Required and optional positionals carry their one-level
/// [`RetainedParamType`] tag; the remaining shapes are kept as presence flags
/// only (a later argument check disqualifies an overload that has any of them
/// rather than reasoning about them precisely).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadSignature {
    /// The required positional parameters, in order, one-level-tagged.
    pub required_positionals: Vec<RetainedParamType>,
    /// The optional positional parameters (`?T`), in order, one-level-tagged.
    pub optional_positionals: Vec<RetainedParamType>,
    /// The declared NAME of each required positional (`str` in `(String str)`),
    /// parallel to `required_positionals`; `None` for an unnamed param. Consumed
    /// by `call.argument-type-mismatch`'s single-overload message (the
    /// reference's ``parameter `str' of `` prefix, `check_rules.rb:2324`).
    pub required_positional_names: Vec<Option<&'static str>>,
    /// The declared name of each optional positional, parallel to
    /// `optional_positionals`; `None` for an unnamed param.
    pub optional_positional_names: Vec<Option<&'static str>>,
    /// Required keyword parameters `(name, type)` in declaration order. The
    /// reference's `MethodParameterBinder` binds a `def`'s keyword slots from
    /// these; `None`-less because an RBS keyword always names its key.
    pub required_keywords: Vec<(&'static str, RetainedParamType)>,
    /// Optional keyword parameters `(?name: T)` in declaration order.
    pub optional_keywords: Vec<(&'static str, RetainedParamType)>,
    /// The declared `**T` rest-keyword type, when present.
    pub rest_keyword: Option<RetainedParamType>,
    /// `true` when the method declares any `(?)` untyped-function overload
    /// (`UntypedFunctionType`, upstream #1430) alongside the typed overloads
    /// this signature represents. The reference
    /// `MethodParameterBinder#apply_rbs_overloads` declines all parameter
    /// binding for such a method; consumers that bind parameters must check
    /// this bit.
    pub has_untyped_overload: bool,
    /// `true` iff the overload declares a rest positional (`*T`).
    pub has_rest_positionals: bool,
    /// `true` iff the overload declares any required keyword.
    pub has_required_keywords: bool,
    /// `true` iff the overload declares any optional keyword.
    pub has_optional_keywords: bool,
    /// `true` iff the overload declares a rest keyword (`**T`).
    pub has_rest_keywords: bool,
    /// `true` iff the overload declares any trailing positional (a positional
    /// after a rest, e.g. `(*T, U)`).
    pub has_trailing_positionals: bool,
    /// `true` iff the overload declares a block the caller MUST supply
    /// (`{ … }`, not `?{ … }`) — the reference's
    /// `OverloadSelector.overload_requires_block?`. A block-less call site never
    /// engages such an overload.
    pub block_required: bool,
    /// `true` iff the overload declares ANY block clause (`{ … }` or `?{ … }`)
    /// — the reference's `OverloadSelector.overload_has_block?`. A block-bearing
    /// call engages only block-declaring overloads first, falling back to
    /// block-ignorable ones when none matches.
    pub has_block: bool,
    /// The method type's BOUNDED type parameters — `[I < _ToInt, T] (I index)`
    /// records `("I", _ToInt)` here and leaves the positional params' `I` as a
    /// raw [`RetainedParamType::Variable`]. The reference substitutes the bound
    /// only in the MULTI-overload channel (`resolve_param_bounds`,
    /// `check_rules.rb`), so consumers apply [`RetainedParamType::substitute_vars`]
    /// at collection time; the single-overload channel sees the raw variable —
    /// which admits `nil` and is never a faithful param — exactly as the
    /// reference declines there.
    pub type_param_bounds: Vec<(&'static str, RetainedParamType)>,
    /// Every type parameter the METHOD TYPE itself binds, bounded or not
    /// (`def m: [T] (T) -> T` records `["T"]`). RBS's `MethodType#sub` drops
    /// these names from the substitution before applying it to the method's
    /// parameters, return type, block and parameter bounds, so a method-level
    /// parameter that shadows a module/class parameter stays a raw variable
    /// (rigor-rs#1367).
    pub type_param_names: Vec<&'static str>,
    /// `true` when THIS overload carries core RBS's
    /// `%a{implicitly-returns-nil}` annotation. The return type is still the
    /// deliberate non-nil reading (`Array#first: () -> E`); the bit exists so
    /// call typing can mark that nil-freeness as optimistic rather than proof,
    /// the reference `OptimisticOrigin` side channel.
    pub implicitly_returns_nil: bool,
    /// The overload's RETURN type in the same retained shape as its
    /// positional parameters. The flat return slot and `return_form` are
    /// all-overloads/verbatim-collapse views; this tree keeps the one overload's
    /// own type variables, generic arguments, unions, optionals and tuples so a
    /// call-site dispatcher can instantiate them against the receiver. Shapes
    /// outside [`RetainedParamType`]'s vocabulary stay opaque `Other` leaves.
    pub return_type: RetainedParamType,
    /// The overload's RETURN type in its VERBATIM written form, whitespace-
    /// normalised (`Array[[ E, X ]]` ⇒ `"Array[[ E, X ]]"`). Two overloads
    /// answer the *same* return iff these strings are equal.
    ///
    /// The flat [`CoreData::method_return`] slot compares only the ERASED head
    /// class, so `Array[[E, X]]` and `Array[Array[E | U]]` "agree" there while
    /// the reference translates them to two distinct types and joins them into
    /// `Dynamic[union]` (upstream #521). This field is what lets a consumer see
    /// that difference. When the source slice is unavailable the builder stores
    /// a per-overload sentinel (`"\0unresolved<i>"`) rather than an empty
    /// string, so an unreadable return never *agrees* with anything — the
    /// conservative direction.
    pub return_form: String,
    /// The same return type lowered to the structural shape the constant
    /// translator already retains. `return_form` remains the equality key the
    /// overload-join consumers read; this tree is additive for callers that
    /// must mint a union or a parameterized class rather than only compare
    /// erased heads.
    pub return_shape: RbsConstantShape,
    /// `true` when the method carries a member-level
    /// `%a{rigor:v1:return: …}` annotation. The reference's RBS::Extended
    /// layer replaces the declared return with that override, which the port
    /// does not translate here, so [`CoreData::concrete_instance_return`]
    /// declines the method rather than answering the overridden declared
    /// return. rigor-rs#1269.
    pub return_override: bool,
    /// `true` when the member carries `%a{rigor:v1:inferred-signature}` — a
    /// fully defaulted rbs-inline skeleton with no authored parameter contract
    /// (upstream #991). `call.wrong-arity` declines it.
    pub inferred_signature: bool,
    /// `true` when the member or this overload carries the bare `%a{pure}`
    /// annotation (`RbsExtended.pure_annotation?`, whitespace tolerated).
    pub pure_annotation: bool,
}

/// Sentinel for a return type that is only knowable at the CALL SITE: a block
/// overload declaring `self` (`Array#each { } -> self`, `Kernel#tap { } ->
/// self`, stored in [`ClassEntry::block_returns`]) or an instance method
/// declaring `instance` (`Hash#compact: () -> instance` since rbs 4.1, stored in
/// [`ClassEntry::methods`]). At lookup time it resolves to the RECEIVER's own
/// class name — the value the accessor was queried with — so `x.tap { } : x`,
/// `arr.each { } : arr` and `h.compact : h`'s class. Resolving to the RECEIVER
/// rather than the declaring class is what makes it right under inheritance:
/// `my_hash.compact` is a `MyHash`, not a `Hash`. A distinct value (not a real
/// class name) so it can never collide with an actual `ClassInstanceType`
/// return.
const SELF_RETURN: &str = "\0self";

/// Drop a [`SELF_RETURN`] sentinel to `None` (⇒ Dynamic) for a lookup whose
/// receiver the flat return slot cannot name — the singleton paths that read an
/// INSTANCE method's return through an `extend` or a base class. Declining is
/// always sound; the sentinel must never escape as a class name.
fn drop_call_site_return(ret: Option<&'static str>) -> Option<&'static str> {
    ret.filter(|r| *r != SELF_RETURN)
}

/// The closed set of class names whose instance type admits a `nil` argument —
/// a faithful copy of the reference `NIL_COMPATIBLE_CLASS_NAMES`
/// (`check_rules.rb:2053`). A `ClassInstance` param admits nil iff its
/// (namespace-stripped) name is one of these: `NilClass` itself, and the three
/// universal ancestors nil is an instance of. Every other concrete class
/// (`String`, `Integer`, …) rejects nil. Consumed by [`CoreData::param_admits_nil`].
const NIL_COMPATIBLE_CLASS_NAMES: [&str; 4] = ["NilClass", "Object", "BasicObject", "Kernel"];

/// One stored method definition as the per-class tables carry it:
/// `(return class name if resolvable, arity envelope, nilable)` — see the
/// `ClassEntry::methods` docs for the slot semantics.
type StoredMethodDef = (Option<&'static str>, ArityEnvelope, bool);

/// Per-class data extracted from RBS: its instance methods (name -> resolved
/// return class + arity), its direct superclass, and its included modules.
#[derive(Default, Clone)]
struct ClassEntry {
    /// `method name -> (return class name if resolvable, arity envelope,
    /// nilable)`. `nilable` is `true` iff the RBS return is an `Optional`
    /// (`String?`) over a resolvable `ClassInstanceType` — i.e. the method
    /// yields `C | nil`. It is `false` for a plain non-optional return, and
    /// is meaningful ONLY when the return class name is `Some` (a `None`
    /// return collapses to Dynamic and carries no nilability). Consumed solely
    /// by `call.possible-nil-receiver` via [`CoreData::method_return_nilable`];
    /// no existing rule reads it (return-class / arity stay as before).
    methods: HashMap<&'static str, (Option<&'static str>, ArityEnvelope, bool)>,
    /// `method name -> TUPLE return element shapes`, populated ONLY for instance
    /// methods whose RBS return is a tuple (`String#partition: (...) -> [String,
    /// String, String]`). ADDITIVE beside `methods`, whose flat return slot
    /// collapses a tuple to `None`: the entries here are a strict extension of
    /// what that path drops, so every existing consumer is unchanged. First write
    /// wins on reopen, mirroring `methods`. See [`tuple_return`].
    tuple_returns: HashMap<&'static str, Vec<RbsReturnShape>>,
    /// The singleton twin of `tuple_returns` (`Process.wait2: (...) -> [Integer,
    /// Process::Status]`).
    singleton_tuple_returns: HashMap<&'static str, Vec<RbsReturnShape>>,
    /// Instance methods whose author-declared RBS return is `void` (ADR-100:
    /// the strongest "do not rely on this return" signal; the reference widens
    /// it to `top` and records a void origin). Meaningful only for keys present
    /// in `methods` from the SAME definition (reopen first-write-wins is
    /// preserved by the merge). Consumed by `static.value-use.void`.
    void_methods: HashSet<&'static str>,
    /// The singleton twin of `void_methods` (`def self.x: () -> void`).
    void_singleton_methods: HashSet<&'static str>,
    /// Instance methods whose EVERY overload declares a `bot` return
    /// (`Kernel#exit`, `Kernel#exec` — `Kernel#sleep`'s mixed overloads and
    /// `Kernel#loop`'s block-free overload do not qualify). Same
    /// first-write-wins reopen discipline as `void_methods`; an overloading
    /// (`...`) reopen keeps the mark only when both sides are all-bot. Read
    /// by [`CoreData::singleton_member_bot_definer`]'s bases walk — the
    /// `branch_terminates?` Bot half for a `<Const>.exit` arm tail
    /// (rigor-rs#1011).
    bot_methods: HashSet<&'static str>,
    /// The singleton twin of `bot_methods` (`def self.x: () -> bot`, and the
    /// singleton half of `def self?.x`).
    bot_singleton_methods: HashSet<&'static str>,
    /// rigor-rs#450: singleton methods whose flat return class came from an
    /// `Optional` (`def self.x: () -> String?` ⇒ `String`, nilable) — the nil
    /// bit the instance side keeps in its slot's flag, which the singleton
    /// slot spends on `ret_instance`. Conservative by construction: any
    /// declaration of the name that reads nilable (an overloading reopen
    /// included) marks it, and merges union, so a stale bit only declines.
    /// Read ONLY by [`CoreData::receiver_singleton_method_return_nilable`].
    nilable_singleton_methods: HashSet<&'static str>,
    /// Instance methods this declaration marks PRIVATE — either per-`def`
    /// (`private def respond_to_missing?: ...`) or by falling under a bare
    /// `private` section modifier. Rides the same first-write-wins reopen
    /// discipline as `void_methods` (it is the same definition's visibility).
    /// Read ONLY by [`CoreData::instance_method_names`], i.e. LSP completion:
    /// the DIAGNOSTIC predicates deliberately ignore it, because a private
    /// method is still *present* and witnessing its absence would be a false
    /// positive (`send(:foo)` and implicit-self calls both dispatch to it).
    private_methods: HashSet<&'static str>,
    /// INSTANCE methods contributed by RBS ATTRIBUTE members — `attr_reader x`
    /// ⇒ `x`, `attr_writer x` ⇒ `x=`, `attr_accessor x` ⇒ both — recorded as
    /// an existence/provenance set alongside `methods`.
    ///
    /// Measured 2026-08-08 (qualified-witnessing S1): rigor-rs's ingestion
    /// simply DROPPED every `Node::Attr*` member, so `URI::Generic#host`
    /// (`stdlib/uri/0/generic.rbs:245`, an `attr_reader`) and
    /// `Gem::Specification#version` read as PROVEN ABSENT. Nothing exercised
    /// that until the class-narrowing witness started resolving qualified guard
    /// classes, at which point it is a live false positive. 47 attribute members
    /// in the vendored stdlib, 58 in the overlay.
    ///
    /// rigor-rs#286 folds the generated reader/writer shapes into `methods` and
    /// `method_overloads`; this set remains the attr-specific provenance the
    /// witness/completion and duplicate-admission paths were built on. It is
    /// not the type carrier.
    attr_methods: HashSet<&'static str>,
    /// Instance-side member name -> whether EVERY declaration of that name on
    /// this class entry sits outside the rbs gem's `core/` and `stdlib/` trees
    /// and outside Rigor's `core_overlay/` (a project, plugin, gem or
    /// collection signature). Read by the receiver floor's
    /// `instance_method_declared_outside_core?`.
    instance_source_outside_core: HashMap<&'static str, bool>,
    /// The SINGLETON twin of [`Self::attr_methods`] (`attr_reader self.x`).
    singleton_attr_methods: HashSet<&'static str>,
    /// Upstream v0.4.2 (#1662): the instance variables this declaration
    /// types — an `@x: T` member, or the slot a non-singleton `attr_*` member
    /// implies (`@name`, unless it names another or none) — for
    /// `def.ivar-write-mismatch`'s "the declaration admits both writes"
    /// silence. The key `*` stands for an `attr_*` whose `(@ivar)` the port
    /// does not resolve (it types an ivar the port cannot name).
    ivar_types: HashMap<&'static str, RetainedParamType>,

    /// `method name -> per-overload positional shapes`, the ATM substrate
    /// (Slice 1). ADDITIVE alongside `methods`: the merged arity/return path
    /// above is untouched; this retains the per-overload, per-parameter detail
    /// that `method_signature` discards. First write wins on reopen (mirroring
    /// `methods`). Read only via [`CoreData::method_overloads`]; no rule wires
    /// it yet.
    method_overloads: HashMap<&'static str, Vec<OverloadSignature>>,
    /// `singleton method name -> per-overload positional shapes`, the ATM
    /// substrate for CLASS-method dispatch (`CGI.parse(...)`, `Base64.decode64`).
    /// The singleton twin of `method_overloads`: populated for `def self.x`
    /// (`Singleton`) AND `def self?.x` (`SingletonInstance`, which also feeds the
    /// instance map). First write wins on reopen. Read only via
    /// [`CoreData::singleton_method_overloads`]; ADDITIVE and output-inert for
    /// every existing rule (the singleton arity/return path is untouched).
    singleton_method_overloads: HashMap<&'static str, Vec<OverloadSignature>>,
    /// Overloads contributed by an OVERLOADING method reopen (`def +:
    /// (BigDecimal) -> BigDecimal | ...` — RBS's trailing `...` appends the
    /// previously-defined overloads). Kept ASIDE from `method_overloads` because
    /// the first-write-wins reopen merge would otherwise drop them; the global
    /// merge PREPENDS these onto the base definition's overload list (RBS
    /// semantics: the reopen's own overloads come first), which is how the
    /// reference renders `5 + nil` as `expected BigDecimal | Integer | Float |
    /// Rational | Complex`. Instance side.
    overloading_method_overloads: Vec<(&'static str, Vec<OverloadSignature>)>,
    /// The singleton twin of `overloading_method_overloads`.
    overloading_singleton_overloads: Vec<(&'static str, Vec<OverloadSignature>)>,
    /// Method names an overloading (`| ...`) declaration wrote on the
    /// instance / singleton side, and names a non-overloading declaration
    /// (plain `def`, attribute, alias) wrote. A name in the first set and not
    /// the second is an overloading-ONLY continuation: RBS's
    /// `MethodBuilder` stores it in `Methods::Definition#overloads` with no
    /// `original`, so `define_method` prepends it to whatever definition was
    /// already imported (`definition.methods`) or raises
    /// `InvalidOverloadMethodError` when there is none (rigor-rs#1368).
    overloading_declared_methods: HashSet<&'static str>,
    overloading_declared_singletons: HashSet<&'static str>,
    original_declared_methods: HashSet<&'static str>,
    original_declared_singletons: HashSet<&'static str>,
    /// rigor-rs#482 — an overloading reopen's own flat signature (`def
    /// camelize: () -> Integer | ...`), with its `void` and `bot` bits. Kept
    /// aside like `overloading_method_overloads`: the reopen's overloads are
    /// prepended to the original's, so the merged method's flat slot is the
    /// two signatures COMBINED ([`combine_overloading`]) — the arity
    /// envelopes unioned, the return kept only where both agree. The
    /// first-write-wins `methods` merge used to drop it, typing the
    /// original's return alone.
    overloading_methods: Vec<(&'static str, MethodSlot, bool, bool)>,
    /// The singleton twin of `overloading_methods`.
    overloading_singletons: Vec<(&'static str, MethodSlot, bool, bool)>,
    /// `(name, singleton?)` keys whose flat slot holds ONLY an overloading
    /// reopen's signature, because no original was merged yet. An original
    /// merged later combines with it instead of losing to it.
    /// The value is the reopen's `(void, bot)` bits.
    overload_pending: HashMap<(&'static str, bool), (bool, bool)>,
    /// Instance method names whose OWN declarations are overloading-only
    /// (`def foo: (...) -> ... | ...`) with no non-overloading original in
    /// this entry. RBS's `define_instance` raises `InvalidOverloadMethodError`
    /// when such a name is pre-imported into a receiver definition that has no
    /// base method for it (the declaring class's superclass is NOT merged by
    /// `define_instance`). Recorded before `resolve_inherited_overloads`
    /// clears `overload_pending`; used by the self-type pre-import simulation.
    overload_only_instance: HashSet<&'static str>,
    /// `method name -> block-overload return class name`, populated ONLY for
    /// methods that declare a block-bearing overload whose return is a
    /// resolvable concrete class (a `ClassInstanceType` like `Hash#filter { }
    /// -> ::Hash[K,V]` / `Enumerable#map { } -> ::Array[U]`) or the literal
    /// receiver itself (a `self` return like `Array#each { } -> self` /
    /// `Kernel#tap { } -> self`). The latter is stored as the sentinel
    /// [`SELF_RETURN`] and resolved to the receiver's own class at lookup time.
    /// Mirrors the reference's `block_required: true` overload selection
    /// (`rbs_dispatch.rb`): a block at the call site picks the block overload,
    /// and ITS return type is what the call yields. Methods with no block
    /// overload, or whose block overload returns a generic/union/void/unknown
    /// shape, are simply absent here (⇒ the block call stays Dynamic / silent).
    block_returns: HashMap<&'static str, &'static str>,
    /// Collection-shape stage 2a/2c: `method name -> the return class agreed by
    /// the BLOCK-FREE overloads alone`, populated ONLY for methods that declare
    /// BOTH a block-bearing and a block-free overload — i.e. exactly the set the
    /// flat `methods` return slot can lose to the block overload's divergent
    /// return. `String#split: (…) -> Array[String] | (…) { … } -> self` and
    /// `Dir.glob: (…) -> Array[String] | (…) { … } -> nil` are the archetypes:
    /// the flat slot collapses to `None` (⇒ Dynamic) even though a BLOCK-FREE
    /// call site unambiguously yields `Array`.
    ///
    /// Read ONLY from the block-free call path
    /// ([`CoreData::method_return_block_free`]), mirroring the reference's
    /// `OverloadSelector` with `block_required: false` — a block call still rides
    /// `block_returns`. Only a bare concrete `ClassInstanceType` return is
    /// recorded, and every block-free overload must agree; `self`/`instance`/
    /// nilable/`void`/union/generic returns and any disagreement are simply
    /// absent (⇒ the existing Dynamic decline, zero-FP).
    block_free_returns: HashMap<&'static str, &'static str>,
    /// The singleton twin of `block_free_returns` (`Dir.glob`, `Dir.[]`).
    singleton_block_free_returns: HashMap<&'static str, &'static str>,
    /// Singleton (class-level) methods `def self.x` (and the singleton half of
    /// `def self?.x`). Keyed by name -> `(resolved return class, arity envelope)`.
    /// The singleton class inherits down the SUPERCLASS chain, so resolving a
    /// class method walks these maps up `superclass`. The return-class slot
    /// mirrors the instance `methods` table's resolution discipline (a single
    /// bare concrete `ClassInstanceType` ⇒ `Some(name)`, else `None`) and is read
    /// ONLY by the sig-gen-only [`Self::declared_singleton_return`]; the existence
    /// check ([`Self::class_has_singleton_method`]) uses just the key set.
    singleton_methods: HashMap<&'static str, (Option<&'static str>, ArityEnvelope, bool)>,
    /// Instance-method aliases `new_name -> old_name` (RBS `alias size length`).
    /// The alias target is resolved at lookup time so `new_name` inherits
    /// `old_name`'s existence / return type / arity (the old name may live on
    /// the same class or anywhere up the ancestor chain).
    aliases: HashMap<&'static str, &'static str>,
    /// Singleton (class-method) aliases `new -> old` (RBS `alias self.pwd
    /// self.getwd`, `alias self.escape self.shellescape`). Resolved at singleton
    /// lookup time over the singleton chain. These are COMMON in core/stdlib
    /// (File/Dir/Shellwords/…); omitting them makes the singleton surface look
    /// complete-but-missing-`new` and witnesses a real class method as absent.
    singleton_aliases: HashMap<&'static str, &'static str>,
    /// Direct superclass name, if any (`None` ⇒ implicit `Object`, except the
    /// roots which are seeded explicitly).
    superclass: Option<&'static str>,
    /// ADR-0042 Slice 5: the superclass reference AS WRITTEN — full namespace
    /// path with a leading `"::"` preserved for an absolute reference
    /// (`"Digest::Class"`, `"::Class"`) — paired with the OUTER lexical
    /// context it must be resolved in (the chain of enclosing declarations'
    /// qualified keys, outermost→innermost; the class itself is NOT in it,
    /// mirroring the reference's `outer_context` for a super clause,
    /// `environment.rb:600`). The short `superclass` field above stays
    /// leaf-only; this is read ONLY by the qualified return-lookup path.
    superclass_written: Option<(&'static str, Vec<&'static str>)>,
    /// ADR-0042 Slice 5: `include` references as written (same spelling rules
    /// as `superclass_written`) paired with their INNER lexical context (which
    /// DOES contain the declaring class itself — the reference resolves member
    /// names in `inner_context`, `environment.rb:608`). Read only by the
    /// qualified return-lookup path; the short `includes` list is unchanged.
    includes_written: Vec<(&'static str, Vec<&'static str>)>,
    /// The [`Self::prepends`] twin carrying the reference AS WRITTEN plus the
    /// INNER lexical context, exactly as `includes_written` does.
    prepends_written: Vec<(&'static str, Vec<&'static str>)>,
    /// A `module` declaration's SELF-TYPE constraints as WRITTEN
    /// (`module PPMethods : _PPMethodsRequired`, `module Kernel : BasicObject`),
    /// paired with the INNER lexical context — RBS's
    /// `Environment#resolve_declaration` passes `inner_context` for a module's
    /// `self_types` (unlike a class's `< X` super clause, which uses the outer
    /// context), so `module A : K` finds `A::K` before `::K`. RBS folds these
    /// into the MODULE'S OWN instance definition (the reference's
    /// `PP::PPMethods` has exactly its 11 declared methods plus the interface's
    /// `text`/`breakable`/`group`, and NOT `Object`'s surface), so the lookups
    /// consult them for the leaf module only and never propagate them to an
    /// includer.
    self_types_written: Vec<(&'static str, Vec<&'static str>)>,
    /// ADR-0042 Slice 5: every INNER lexical context this entry's members were
    /// ingested under — one per reopen spelling, deduped (`class Digest::Class`
    /// contributes `["Digest::Class"]`; a `module Digest; class Class` reopen
    /// would contribute `["Digest", "Digest::Class"]`). Member-level type
    /// references whose namespace the flat tables discarded (return-class
    /// leaves, block-return leaves) resolve against ALL of these and must
    /// agree — any disagreement declines (FP-safe under-emit, never a guess).
    member_ctxs: Vec<Vec<&'static str>>,
    /// Issue #168: every name-bearing type this entry's members REFERENCE —
    /// the port's `unresolved_referenced_types` input (`collect_member_references`
    /// / `collect_type_references` in the reference loader): instance-side method
    /// signatures (all overloads, `initialize` and `def self.x` excluded —
    /// `validate_type_params` never reaches them), non-singleton attribute
    /// types, include/extend/prepend type ARGUMENTS, superclass type
    /// arguments, and module self-type arguments — with each name stored the
    /// way `resolve_type_names` left it (`use`-mapped / `::`-anchored /
    /// root-only). Header NAMES (the superclass itself, a mixin's module
    /// name, a module self-type's name) are deliberately NOT here: the
    /// reference fails the whole definition build on those rather than
    /// stubbing them, which `project_sig_chain_ok` mirrors instead. Read
    /// only by [`synthesize_missing_referenced_types`].
    referenced_type_names: Vec<&'static str>,
    /// The type names the class's INSTANCE-side member signatures write,
    /// restricted to members the definition build actually resolves: plain
    /// (non-`...`-overloading) non-singleton `def`s (except `initialize`),
    /// non-singleton attribute types, and the type ARGUMENTS of `super` /
    /// module-self-type clauses. Read by the type-param-mismatch spread
    /// (rigor-rs#493 item 12): a member signature naming a decl whose
    /// merged type params disagree (`class Hash` vs `Hash[K, V]`) fails the
    /// naming class's instance build with `GenericParameterMismatchError`.
    /// Deliberately narrower than [`Self::referenced_type_names`], which
    /// keeps `...` overload names for the stub pass.
    instance_member_refs: Vec<&'static str>,
    /// The type-parameter count each DECLARATION of this class/module wrote
    /// (`class Hash` pushes `0`, `class Array[T]` pushes `1`), appended by
    /// every decl the class merges (deduped per count). RBS validates a
    /// merged class's declarations share one param arity: two different
    /// counts is `GenericParameterMismatchError` and the definition fails to
    /// build — rigor-rs#493 item 12, `class Hash` reopening `Hash[K, V]`.
    decl_type_params: Vec<usize>,
    /// Issue #1105: the REQUIRED (no-default) type-parameter count the first
    /// declaration wrote. With `decl_type_params` (the maximum) it bounds the
    /// argument count a superclass / mixin / self-type application must
    /// supply (`RBS::InvalidTypeApplicationError.check!`).
    type_param_required: Option<usize>,
    /// The declaration's type-parameter NAMES in order (`class Array[E]` ⇒
    /// `["E"]`) — the names `RBS::DefinitionBuilder#build_type_vars` zips
    /// with a receiver's type arguments when instantiating a method return.
    /// Retained only in the qualified registry; a reopen with no parameters
    /// never erases the first non-empty list.
    type_param_names: Vec<&'static str>,
    /// Issue #1105: how many plain `@x: T` members this class's declarations
    /// wrote, summed across reopens. Attribute-derived ivars are not counted:
    /// RBS ignores them when it checks for a duplicated variable.
    plain_ivar_counts: HashMap<&'static str, usize>,
    /// Issue #1105: the `self.@x: T` (class-instance variable) twin of
    /// [`Self::plain_ivar_counts`].
    plain_civar_counts: HashMap<&'static str, usize>,
    /// `true` when this name was declared as a `module` (not a `class`) in RBS —
    /// the analogue of the reference's `Environment#rbs_module?`. Read ONLY by
    /// `call.raise-non-exception`'s instance path (a value typed as a module
    /// includer could be an Exception at runtime, so it must stay silent). Set on
    /// the module ingest, OR-merged across reopens.
    is_module: bool,
    /// Included module names (in source order).
    includes: Vec<&'static str>,
    /// `prepend`ed module names (in source order). A prepended module sits
    /// BEFORE the prepending class in Ruby's method resolution order (an
    /// `include` sits after it), so the walks push these ahead of the class
    /// itself — first-definer-wins then matches RBS's own linearization.
    /// Without them `class LoadError; prepend DidYouMean::Correctable; end`
    /// contributed nothing and `LoadError#corrections` read as proven-absent
    /// (a false positive) while the reference resolves it.
    prepends: Vec<&'static str>,
    /// `extend`ed module names (in source order). An `extend M` directive folds
    /// `M`'s INSTANCE methods into THIS class/module's SINGLETON surface (the
    /// class object gains them as class methods — e.g. `SecureRandom` does
    /// `extend Random::Formatter`, so `SecureRandom.hex` is a real class method).
    /// The SHORT-map consumers read this; the qualified singleton surface
    /// reads [`Self::extends_written`] instead, which resolves the name as
    /// WRITTEN in its member context (rigor-rs#908 review: a flat `class
    /// Foo::Bar; extend Util` resolves `Util` at ROOT only — a `Foo::Util`
    /// module must NOT answer it — and an `extend` landing on a class is
    /// `RBS::MixinClassError`, which fails the whole definition).
    extends: Vec<&'static str>,
    /// The same `extend` members as `(written name, member ctx)` pairs —
    /// [`Self::includes_written`]'s shape — for the qualified singleton
    /// surface, which resolves them through
    /// [`Self::resolve_written_ref`].
    extends_written: Vec<(&'static str, Vec<&'static str>)>,
    /// The type arguments written on each `extend`, parallel to
    /// [`Self::extends_written`] (same index/order). Retained so a generic
    /// `extend M[Integer]` substitutes M's type parameters in the singleton
    /// method signatures it contributes (rigor-rs#1360).
    extends_args: Vec<Vec<RetainedParamType>>,
    /// `true` when the REFERENCE cannot build this class's INSTANCE definition —
    /// `RbsLoader#instance_definition` fail-softs to `nil`, so every instance
    /// call on it degrades to `Dynamic[Top]` and the oracle is silent about it.
    /// See [`UNBUILDABLE_DEFINITIONS`] for the mechanism and the provenance of
    /// the set. Set post-`finish` by [`mark_unbuildable_definitions`], which also
    /// EMPTIES the instance-side tables so no return type resolves either — the
    /// two halves together are what "the definition is nil" means.
    instance_unbuildable: bool,
    /// The singleton twin of [`Self::instance_unbuildable`]. Tracked SEPARATELY
    /// because the reference builds the two sides independently and they fail
    /// independently: `Bundler` and `Gem::Requirement` build their instance
    /// definition fine and only their SINGLETON build raises, so the oracle still
    /// witnesses their instance methods. Conflating the two would be FP-safe but
    /// would silence rigor-rs where the oracle speaks.
    singleton_unbuildable: bool,
    /// `true` alongside [`Self::instance_unbuildable`] when the nil def
    /// contributes EMPTY surface but leaves DESCENDANTS' builds intact — the
    /// `GenericParameterMismatchError` family (rigor-rs#493 item 12). The
    /// reference builds `Integer`'s def fine over a nil `Kernel` def
    /// (`i.wut` still fires under a bare `class Hash`), so ancestor walks
    /// traverse this flag where [`Self::instance_unbuildable`] alone stops
    /// them. The class's own surface stays degraded: a carrier typed as it
    /// still reads `Dynamic[top]`.
    instance_def_nil: bool,
    /// The singleton twin of [`Self::instance_def_nil`] — `String.zork`
    /// fires under a bare `class Hash` while `Kernel.zork` goes silent.
    singleton_def_nil: bool,
    /// rigor-rs#1278: the instance definition failed ONLY on a project alias
    /// whose original the declaring module itself could not see, while an
    /// includer may still supply it. Its declaration tables stay intact so a
    /// rescued includer can import and resolve them in its own context, but
    /// the receiver itself still reads `Dynamic[top]`.
    instance_alias_only: bool,
    /// The singleton twin of [`Self::instance_alias_only`].
    singleton_alias_only: bool,
    /// True when the instance definition's build failure is an
    /// `InvalidOverloadMethodError` on an overloading-only member (rigor-rs#1368):
    /// the declaration tables stay available to an includer/extender whose
    /// earlier layers supply the original, while the module's own receiver
    /// declines. Context validation in `apply_soft_overload_failures` decides
    /// which users fail.
    overload_soft_instance: bool,
}

impl ClassEntry {
    /// Whether `name` on the instance side is declared ONLY by overloading
    /// (`| ...`) members — no plain def, attribute or alias supplies the
    /// original definition (rigor-rs#1368).
    fn is_overloading_only_method(&self, name: &str) -> bool {
        self.overloading_declared_methods.contains(name)
            && !self.original_declared_methods.contains(name)
    }

    /// The singleton twin of [`Self::is_overloading_only_method`].
    fn is_overloading_only_singleton(&self, name: &str) -> bool {
        self.overloading_declared_singletons.contains(name)
            && !self.original_declared_singletons.contains(name)
    }

    /// Record one instance-side member declaration's provenance: `true` when
    /// the declaration sits outside core/stdlib and Rigor's core overlay (a
    /// project, plugin, gem or collection signature). A name is
    /// "declared outside core" only when EVERY declaration of it is.
    fn record_instance_source(&mut self, name: &'static str, outside_core: bool) {
        let slot = self.instance_source_outside_core.entry(name).or_insert(true);
        *slot = *slot && outside_core;
    }

    /// upstream #2438 — the surface test of `memberless_project_class?`
    /// (`RbsLoader#surface_member?`): a declaration holds a surface member
    /// when it declares a `MethodDefinition`, `Attribute`, `Alias` or
    /// `Mixin`; one holding none of those is "member-less", so the class's
    /// singleton surface is only what source decides (the type params,
    /// self-type clauses, ivar types and written superclass a decl may
    /// still carry are not members).
    fn memberless(&self) -> bool {
        self.methods.is_empty()
            && self.singleton_methods.is_empty()
            && self.aliases.is_empty()
            && self.singleton_aliases.is_empty()
            && self.attr_methods.is_empty()
            && self.singleton_attr_methods.is_empty()
            && self.extends.is_empty()
            && self.extends_written.is_empty()
            && self.includes.is_empty()
            && self.prepends.is_empty()
            && self.includes_written.is_empty()
            && self.prepends_written.is_empty()
            && self.overloading_methods.is_empty()
            && self.overloading_singletons.is_empty()
    }
}

/// Which signature source the loaded [`CoreData`] was built from. Surfaced by
/// `rigor doctor` so the embedded-vs-override coverage state is observable
/// (audit-R1 / ADR-0007): the standalone default is [`Embedded`](RbsSource::Embedded),
/// the out-of-band refresh seam is [`Override`](RbsSource::Override), and
/// [`Stub`](RbsSource::Stub) is the degenerate "nothing parsed" fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RbsSource {
    /// The build-time-embedded vendored RBS set (the standalone default — no
    /// runtime filesystem dependency).
    Embedded,
    /// The `RIGOR_RBS_CORE_DIR` override directory was set AND usable; the path
    /// carried is the dir that was ingested.
    Override(String),
    /// Neither the override nor the embedded set yielded any classes — the
    /// hardcoded conservative stub.
    Stub,
}

/// One exactly reconstructed `RBS::DefinitionBuilder` failure tuple — the
/// reference's `[error class, member, source files]` triple for one class.
/// `class` and `member` use the reference's spellings: `class` has no leading
/// `::`; a member that is a method/constant keeps its leading `::`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionBuildFailure {
    pub class: &'static str,
    pub error_class: &'static str,
    pub member: Option<&'static str>,
    /// Absolute signature files contributing to the exception's locations.
    pub files: Vec<&'static str>,
    /// Issue #997: the `RBS::NoTypeFoundError` detail — `[token, location,
    /// refinement_hint]` — for the advice sentence that replaces the
    /// duplicate-declaration wording. `None` for every other failure kind.
    pub unresolved: Option<UnresolvedTypeDetail>,
}

/// The unresolved-name detail a `NoTypeFoundError` failure carries into the
/// run-level row's advice sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedTypeDetail {
    pub token: String,
    pub location: Option<String>,
    pub refinement_hint: Option<String>,
}

/// The definition-build facts a run can report exactly. `failures` contains
/// only classes whose failure kind and provenance the port reconstructs;
/// `unclassified` names failures the port knows exist but cannot print
/// byte-identically, so the caller can decline the whole row rather than emit
/// a partial class list.
#[derive(Clone, Debug, Default)]
pub struct DefinitionBuildFacts {
    pub failures: HashMap<&'static str, DefinitionBuildFailure>,
    pub unclassified: HashSet<&'static str>,
}

/// One project/collection signature file quarantined during the environment
/// build — the reference's `RbsLoader#quarantined_signatures` pair
/// `[absolute_path, note]`. Parse-quarantined files come first (sorted), then
/// collision- and unresolvable-`use`-quarantined files (sorted), matching the
/// reference's `parse_quarantined + collision_quarantined.reject(...)` order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuarantinedSignature {
    pub path: &'static str,
    pub note: String,
}

/// Lower a retained parameter type to the constant-shape carrier used by the
/// return translator (rigor-rs#1368). Used when an `extend` substitution binds
/// a module type variable to a concrete retained type.
fn retained_param_to_const_shape(t: &RetainedParamType) -> RbsConstantShape {
    use RbsConstantShape as S;
    match t {
        RetainedParamType::ClassInstance(name, args) => S::ClassInstance(
            name,
            args.iter().map(retained_param_to_const_shape).collect(),
        ),
        RetainedParamType::Alias(name, args) => {
            S::Alias(name, args.iter().map(retained_param_to_const_shape).collect())
        }
        RetainedParamType::Interface(_, _) => S::Unknown,
        RetainedParamType::Variable(name) => S::Variable(name),
        RetainedParamType::Union(members) => S::Union(
            members.iter().map(retained_param_to_const_shape).collect(),
        ),
        RetainedParamType::Optional(inner) => {
            S::Optional(Box::new(retained_param_to_const_shape(inner)))
        }
        RetainedParamType::Intersection(members) => S::Intersection(
            members.iter().map(retained_param_to_const_shape).collect(),
        ),
        RetainedParamType::Tuple(members) => S::Tuple(
            members.iter().map(retained_param_to_const_shape).collect(),
        ),
        RetainedParamType::Bool => S::Bool,
        RetainedParamType::Singleton(name) => S::ClassSingleton(name),
        RetainedParamType::Record(fields) => {
            let mut out = Vec::with_capacity(fields.len());
            for (k, t, opt) in fields {
                let key = match k {
                    rigor_types::ShapeKey::Sym(s) | rigor_types::ShapeKey::Str(s) => intern(s),
                    _ => return S::Unknown,
                };
                out.push((key, retained_param_to_const_shape(t), *opt));
            }
            S::Record(out)
        }
        RetainedParamType::Proc(_) => S::Proc,
        RetainedParamType::Literal(scalar) => S::Literal(scalar.clone()),
        RetainedParamType::Other(text) => match text.trim() {
            "nil" => S::Nil,
            "bool" => S::Bool,
            "self" => S::SelfType,
            "instance" => S::InstanceType,
            "top" | "void" => S::Top,
            "bot" => S::Bot,
            "true" => S::Literal(rigor_types::Scalar::Bool(true)),
            "false" => S::Literal(rigor_types::Scalar::Bool(false)),
            _ => S::Unknown,
        },
    }
}

/// Substitute module/class type variables through a retained constant shape
/// (rigor-rs#1368): the `return_shape` twin of
/// [`RetainedParamType::substitute_vars`], used when an `extend M[Integer]`
/// overload's return is selected at a call site.
fn substitute_const_shape(
    shape: &RbsConstantShape,
    subst: &[(&'static str, RetainedParamType)],
) -> RbsConstantShape {
    use RbsConstantShape as S;
    match shape {
        S::Variable(name) => match subst.iter().find(|(n, _)| n == name) {
            Some((_, bound)) => retained_param_to_const_shape(bound),
            None => S::Variable(name),
        },
        S::ClassInstance(name, args) => S::ClassInstance(
            name,
            args.iter().map(|a| substitute_const_shape(a, subst)).collect(),
        ),
        S::ClassSingleton(name) => S::ClassSingleton(name),
        S::Literal(scalar) => S::Literal(scalar.clone()),
        S::Proc => S::Proc,
        S::Nil => S::Nil,
        S::Bool => S::Bool,
        S::Optional(inner) => {
            S::Optional(Box::new(substitute_const_shape(inner, subst)))
        }
        S::Union(members) => S::Union(
            members.iter().map(|m| substitute_const_shape(m, subst)).collect(),
        ),
        S::Tuple(members) => S::Tuple(
            members.iter().map(|m| substitute_const_shape(m, subst)).collect(),
        ),
        S::Record(fields) => S::Record(
            fields
                .iter()
                .map(|(k, ty, opt)| (*k, substitute_const_shape(ty, subst), *opt))
                .collect(),
        ),
        S::Intersection(members) => S::Intersection(
            members.iter().map(|m| substitute_const_shape(m, subst)).collect(),
        ),
        S::Alias(name, args) => S::Alias(
            name,
            args.iter().map(|a| substitute_const_shape(a, subst)).collect(),
        ),
        S::SelfType => S::SelfType,
        S::InstanceType => S::InstanceType,
        S::Top => S::Top,
        S::Bot => S::Bot,
        S::Unknown => S::Unknown,
    }
}

/// The loaded core data backing [`crate::CoreIndex`] and the free
/// `method_return` / `method_arity` functions.
pub struct CoreData {
    /// Which signature source this data was built from (embedded / override /
    /// stub). Informational only — used by `rigor doctor` to report the active
    /// RBS coverage source.
    source: RbsSource,
    /// `class name -> entry`. Keys are `&'static str` (leaked once at load) so
    /// resolved return-class names can flow out as `&'static str`.
    classes: HashMap<&'static str, ClassEntry>,
    /// Byte length of the longest key in `classes` — the early-out bound for
    /// [`Self::knows_class`] (rigor-rs#657: a deep `A::A::…` `ConstantRead`
    /// hashes its whole ~depth² name otherwise; a name longer than every
    /// registered key cannot be present, so the hash is skipped).
    max_class_key_len: usize,
    /// The same bound for `toplevel_classes` / `qualified`.
    max_toplevel_key_len: usize,
    max_qualified_key_len: usize,
    /// Short names that were declared at GENUINE top level (empty namespace) in
    /// at least one declaration — e.g. `class Time` ⇒ `"Time"`, but a name that
    /// only ever appears namespaced (`class Process::Status`) is NOT here. Used
    /// by [`Self::knows_toplevel_class`] so an ambiguous short name shared by a
    /// project class and a namespaced stdlib class is not falsely treated as a
    /// known top-level core class (defect 2).
    toplevel_classes: HashSet<&'static str>,
    /// Class names INTRODUCED by project-`sig/` ingestion (ADR-0033) — those the
    /// project's own signatures declared that no bundled (core/stdlib/plugin) RBS
    /// already carried. The dispatch rules treat these as AUTHORITATIVE for
    /// witnessing an `X.new` instance method typo (the reference witnesses a
    /// project-sig class but stays lenient on a bundled stdlib/gem class like
    /// `Pathname`), so this set is the provenance gate that keeps the two apart.
    /// Empty when no `sig/` was ingested.
    project_sig_classes: HashSet<&'static str>,
    /// ADR-0042 Slice 4: the QUALIFIED-key twin of `project_sig_classes` — the
    /// fully-qualified names the project `sig/` INTRODUCED (`Outer::Inner`),
    /// so a `.new` typo on a NESTED project-sig class witnesses through the
    /// qualified path the reference uses (`is_project_sig_class` is short-key
    /// and would miss `Outer::Inner`).
    qualified_project_sig_classes: HashSet<&'static str>,
    /// Upstream v0.5.1 (#3769) — the classes/modules declared by Ruby core or
    /// a stdlib library (`RbsLoader#core_or_stdlib_class?`), attributed by the
    /// signature file they came from (the vendored `core/` + `stdlib/`, never
    /// the rigor overlay or a project `sig/`). Read only by `same_definer?`'s
    /// `core_answers?` discharge.
    core_stdlib_classes: Arc<HashSet<&'static str>>,
    /// Issue #159: the members of `qualified_project_sig_classes` whose FIRST
    /// declaring file's glob spelling is under no configured signature path
    /// as SPELLED (`signature_paths: [Sig]` over `sig/`). The run-stats
    /// summary leaves them out of `project sig/`, as `RunStats.
    /// partition_classes`' `start_with?` prefix test does there. Telemetry
    /// only: every analysis predicate reads the full set.
    stats_unattributed_classes: HashSet<&'static str>,
    /// ATM substrate (Slice 1): `type` alias name → its right-hand-side one-level
    /// [`RetainedParamType`] tag (`type string = String | _ToStr` ⇒
    /// `"string" → Union([ClassInstance("String", []), Interface("_ToStr", [])])`).
    /// The RHS is stored RAW (aliases inside it are NOT expanded); bounded
    /// expansion with a cycle cap is Slice 2's job. Read only via
    /// [`Self::resolve_type_alias`]; no rule wires it yet.
    type_alias_defs: HashMap<&'static str, RetainedParamType>,
    /// ATM substrate: `type` alias name → its declared type parameter names
    /// (`type range[T] = ...` ⇒ `"range" → ["T"]`; a nullary alias maps to an
    /// empty vec). A use site `range[int]` substitutes positionally — the
    /// reference `expand_alias2(name, args)` semantics — when the
    /// translated-describe label expands the alias. Read via
    /// [`Self::type_alias_params`].
    type_alias_params: HashMap<&'static str, Vec<&'static str>>,
    /// ATM substrate (Slice 1): `interface` name → its method names, flattened
    /// over its included interfaces (`interface _ToStr; def to_str: ...; end` ⇒
    /// `"_ToStr" → ["to_str"]`; `interface _B; include _A; ...` carries `_A`'s
    /// methods too). Read via [`Self::interface_methods`] and the self-type /
    /// extended-module surface walks. A cyclic or unresolvable include graph is
    /// omitted (the reference's `build_interface` raises there), so callers
    /// read `None` and decline.
    interface_method_names: HashMap<&'static str, Vec<&'static str>>,
    /// Signature tables of the same flattened interfaces (rigor-rs#1302):
    /// return/arity/overloads/etc., so an alias resolved through a module
    /// self-type that names an interface carries the original signature.
    interface_members: HashMap<&'static str, Arc<InterfaceMembers>>,
    /// Issue #1522 (upstream #3597) — interface names whose EVERY ingested
    /// declaration came from a project `signature_paths:` file (the reference
    /// `Environment::ProjectAuthoredInterfaces`). Built, plugin, collection
    /// and (declined) inline declarations are excluded. Read by
    /// [`Self::project_authored_interface`].
    project_authored_interfaces: HashSet<&'static str>,
    /// ADR-0042 Slice 1: the qualified-key registry — `"ERB::Util"` and
    /// `"CGI::Util"` are DISTINCT entries here, unlike `classes` where both
    /// collapse onto the shared short key `"Util"`. PURELY ADDITIVE: no
    /// existing accessor reads this; it backs only the new
    /// `knows_qualified_class` / `qualified_declares_instance` /
    /// `qualified_declares_singleton` accessors below (Slice 2's seam).
    qualified: HashMap<&'static str, ClassEntry>,
    /// ADR-0042 Slice 1: leaf (short) name -> the qualified keys sharing it.
    /// Backs [`Self::resolve_short_unambiguous`].
    short_to_qualified: HashMap<&'static str, Vec<&'static str>>,
    /// Collection-shape stage 2b: TOP-LEVEL RBS **object constant**
    /// declarations — `ENV: RBS::Unnamed::ENVClass`, `ARGV: Array[String]`,
    /// recorded under the declared type's LEAF name (`ENVClass`), the same short
    /// key the class tables use —
    /// `STDOUT: IO` — mapped to the declared type's class name. The whole
    /// vendored set is 18 declarations; only those whose declared type is a bare
    /// `ClassInstanceType` are recorded (`CROSS_COMPILING: true?` is not one).
    ///
    /// Nested constant declarations (`class Float; INFINITY: Float; end`) are
    /// deliberately NOT recorded: their name is namespace-relative and the flat
    /// key would be wrong. First write wins.
    ///
    /// Read via [`Self::object_constant_class`] from ONE place — the typer's
    /// constant-receiver arm, which types the CALL's return, never the constant
    /// itself. So this adds no new witnessing surface for the constant.
    object_constants: HashMap<&'static str, &'static str>,
    /// rigor-rs#878 — EVERY RBS constant declaration (top-level `ARGV:` /
    /// `Float::DIG:` AND member `K: T` inside a class/module body), keyed by
    /// its qualified name (no `::` marker, the [`qualified_name`] convention),
    /// mapped to its retained declared type — the `rbs_loader.constant_type`
    /// half of the reference's `Environment#constant_for_name`. First write
    /// wins. Read via [`Self::constant_type`].
    ///
    /// [`qualified_name`]: fn@qualified_name
    constant_types: HashMap<&'static str, RbsConstantShape>,
    /// Issue #168: the qualified name of EVERY type the loaded env declares —
    /// classes, modules, interfaces, type aliases and class/module aliases —
    /// the `RBS::TypeNameResolver#all_names` analogue. The member-level
    /// resolver consults `qualified` (classes only) because a return can only
    /// ever mint a class nominal; the missing-type scan and the
    /// `resolve-type-names: false` root check must answer about ANY declared
    /// type, so this wider set rides along.
    type_names: HashSet<&'static str>,
    /// Issue #168: qualified names the missing-referenced-type stub pass
    /// SYNTHESIZED — the reference's `synthesized_type_names`. A receiver
    /// typed by one is `Dynamic[top]` there (never a method-bearing class),
    /// so the undefined-method gates must never witness through them either.
    synthesized_type_names: HashSet<&'static str>,
    /// Issue #129: the `rigor:v1:conforms-to` scan tables (see
    /// [`conformance`]). Read only by [`Self::conformance_findings`].
    conformance: conformance::ConformanceData,
    /// Issue #287: exact/unknown `RBS::DefinitionBuilder` failure tuples for
    /// the run-level `rbs.coverage.definition-build-failed` row.
    definition_build_facts: DefinitionBuildFacts,
    /// Upstream #3837/#3860: project/collection signature files quarantined
    /// for a parse failure, an insert collision, or an unresolvable wildcard
    /// `use` — the reference's `RbsLoader#quarantined_signatures`, parse list
    /// first then collision/`use` list.
    quarantined_signatures: Vec<QuarantinedSignature>,
    /// True when the quarantine list cannot be proven complete (a signature
    /// file unreadable/non-UTF-8, a non-UTF-8 glob name, a NUL byte, or the
    /// `resolve-type-names` magic comment). The run-level row is declined.
    quarantine_incomplete: bool,
    /// rigor-rs#658 — memoized [`Self::ancestors`] chains, keyed by the
    /// class's interned `classes` key. The chain is a pure function of
    /// `classes` (immutable once loaded), but each answer rebuilt a `Vec`
    /// and a `HashSet` and re-hashed every ancestor name — a `v.push(1)`
    /// × N chain re-collected `Array`'s chain per `type_call` level, the
    /// sampled `collect` / hashing hot leaves. `Mutex` keeps `CoreData`
    /// `Sync` for the file-parallel walk.
    ancestors_memo: Mutex<HashMap<&'static str, AncestorChain>>,
    /// rigor-rs#658 — per-(class, method) instance-method resolution
    /// answers, keyed by the class's interned `classes` key then the method
    /// name. The short-key instance lookups all begin
    /// `ancestors(class)` + `lookup_*_on_chain(method)`, and a receiver
    /// chain's `type_call` asked the same `("Array", "push")` queries once
    /// per level.
    method_memo: Mutex<HashMap<&'static str, MethodMemo>>,
    /// rigor-rs#1223/#1232 — module surfaces of the `extend` walk, kept
    /// across queries: rebuilding them per query is polynomial on wide or
    /// deep self-type alias chains.
    extended_surface_memo: Mutex<ExtendedSurfaceMemo>,
    /// ADR-26 — the `open_receivers:` of every loaded plugin or ADR-72
    /// overlay (reference `registry.open_receiver?` and
    /// `GEM_OVERLAY_OPEN_RECEIVERS` behind `gem_overlay_loaded?`). Kept when
    /// the plugin's file stands down (issue #170): both gates ask whether
    /// the plugin or overlay is loaded, not whether its declaration built.
    open_receivers: Vec<&'static str>,
    /// Issue #3541 — the receiver floor's per-loader cache: class name -> the
    /// instance method names whose declarations all sit outside core/stdlib
    /// and the core overlay. Mirrors `ReceiverSurface`'s
    /// `@receiver_surface_cache`; the ancestor list it caches beside is
    /// already memoised by `ancestors_memo`.
    receiver_surface_memo: Mutex<HashMap<&'static str, HashSet<&'static str>>>,
}

/// A module's completed method surface; `None` for a cyclic or unresolved one
/// (callers treat that conservatively as present).
type Surface = Option<Arc<HashSet<&'static str>>>;

/// rigor-rs#1223: memo for the extended-module surface walk, keyed by
/// `(qualified registry?, module)`. A surface is `Some` only when its whole
/// dependency graph is acyclic and resolved, so a cached value never depends on
/// which query computed it. `stack` is empty between queries.
#[derive(Default)]
struct ExtendedSurfaceMemo {
    define_instance: HashMap<(bool, &'static str), Surface>,
    build_instance: HashMap<(bool, &'static str), Surface>,
    self_type: HashMap<(bool, &'static str), Surface>,
    stack: HashSet<(SurfaceKind, bool, &'static str)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SurfaceKind {
    DefineInstance,
    BuildInstance,
    SelfType,
}

/// Mutable state of one `qualified_ancestors` walk.
#[derive(Default)]
struct QualifiedWalk {
    order: Vec<&'static str>,
    seen: HashSet<&'static str>,
    on_stack: HashSet<&'static str>,
    checked: HashSet<&'static str>,
    ok: bool,
}

/// Selector-local acceptance of one overload parameter against a concrete
/// argument class (rigor-rs#1352). `Yes` is a proven accept, `No` a proven
/// reject, and `Maybe` a shape the port cannot decide (literals, tuples,
/// intersections, variables, engaged rest/trailing params). A `Maybe` keeps
/// the overload in the candidate set but prevents it from being picked alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectorAcceptance {
    Yes,
    Maybe,
    No,
}

impl CoreData {
    /// Build from the real RBS universe (the reference's default: ALL of
    /// `core/*.rbs` ⊕ the `DEFAULT_LIBRARIES` stdlib set). Never panics: any
    /// per-file parse error is skipped, and stdlib reopens of core classes
    /// (`class Hash ...`) merge into the existing entry (see [`Builder::merge`]).
    ///
    /// **Default:** ingest the build-time-[`EMBEDDED_RBS`] vendored set — no
    /// runtime filesystem dependency (ADR-0007). **Override:** if
    /// `RIGOR_RBS_CORE_DIR` is set, read from that directory at runtime exactly
    /// as before (the out-of-band stdlib-RBS refresh seam, audit-R2): the WHOLE
    /// dir plus the `DEFAULT_LIBRARIES` stdlib closure rooted at `<dir>/../stdlib`.
    /// The embedded path feeds the SAME bytes to the SAME parser as the override
    /// path ([`ingest_group`]), so the resulting index is byte-identical to
    /// what the override dir produced when it holds the same signatures.
    pub fn load() -> Self {
        Self::load_with_plugins(&[])
    }

    /// Build the core data, THEN ingest each bundled plugin's RBS on top
    /// (ADR-25, config-gated). With `plugins` empty this is byte-identical to
    /// [`Self::load`] — the default no-config path is unchanged.
    ///
    /// The core source is resolved exactly as [`Self::load`] does (the
    /// `RIGOR_RBS_CORE_DIR` override if set, else the embedded vendored set),
    /// and each plugin's `(name, contents)` entries are then fed to the SAME
    /// [`ingest_group`] / `ruby-rbs` parser. The existing [`Builder::merge`]
    /// reopen-union folds each plugin's reopened `class String ... def squish`
    /// into the EXISTING `String` entry, so the plugin selectors join the core
    /// surface — byte-identical to feeding the reference's bundled RBS through
    /// the core path (the zero-FP keystone). Unknown plugin ids are filtered out
    /// by the caller ([`crate::CoreIndex::with_plugins`]); here every entry is a
    /// real bundled payload.
    pub fn load_with_plugins(plugins: &[&crate::plugins::BundledPlugin]) -> Self {
        Self::load_for_project(plugins, &[])
    }

    /// Build the core data + bundled plugins (as [`Self::load_with_plugins`]),
    /// THEN ingest each project signature directory's `*.rbs` on top (ADR-0033).
    /// With `sig_dirs` empty this is byte-identical to [`Self::load_with_plugins`],
    /// so the no-config / no-`sig/` path is unchanged.
    ///
    /// The project sig is folded through the SAME native `ruby-rbs` parser and
    /// the SAME reopen-union [`Builder::merge`] as core + plugin RBS — no Ruby
    /// runtime, no new format (the ADR-0007 project-signature leg). A project's
    /// own classes thereby join the loaded set, so [`Self::knows_class`] (the
    /// dispatch-rule gate, the analogue of the reference's `rbs_class_known?`)
    /// witnesses them. A `sig_dir` that doesn't exist on disk is inert
    /// ([`ingest_project_dirs`] skips a non-directory). User-authored RBS degrades
    /// soundly: a per-file parse failure drops only that file's declarations
    /// (ADR-0016), and there is no global resolve pass that a malformed file
    /// could collapse (ADR-0033).
    pub fn load_for_project(
        plugins: &[&crate::plugins::BundledPlugin],
        sig_dirs: &[PathBuf],
    ) -> Self {
        Self::load_for_project_parts(plugins, sig_dirs, &[])
    }

    /// [`Self::load_for_project`] with the rbs-collection gem dirs apart from
    /// the `signature_paths:` ones. Both are project signature files to every
    /// rule; only the `conforms-to` scan tells them apart (issue #129: a class
    /// first declared by a collection gem sits where the port cannot place it
    /// in the reference's declaration order, so its directives stay silent).
    pub fn load_for_project_parts(
        plugins: &[&crate::plugins::BundledPlugin],
        sig_dirs: &[PathBuf],
        collection_dirs: &[PathBuf],
    ) -> Self {
        Self::load_for_project_core(plugins, sig_dirs, collection_dirs, None)
    }

    /// [`Self::load_for_project_parts`] with upstream v0.4.7's `core_root:`
    /// (#2517): when `core_root` is set, every `**/*.rbs` under it (sorted)
    /// is ingested IN PLACE OF the embedded `core/` — the reference hands the
    /// directory to `RBS::EnvironmentLoader.new(core_root:)`, so the default
    /// core is never loaded beside it — while the stdlib closure and the
    /// rigor-owned overlay still come from the embedded set, as the
    /// reference's library repository and `core_overlay/` do. The caller has
    /// validated the directory.
    pub fn load_for_project_core(
        plugins: &[&crate::plugins::BundledPlugin],
        sig_dirs: &[PathBuf],
        collection_dirs: &[PathBuf],
        core_root: Option<&std::path::Path>,
    ) -> Self {
        let plugins: Vec<(&crate::plugins::BundledPlugin, bool)> =
            plugins.iter().map(|p| (*p, true)).collect();
        Self::load_for_project_deferred(&plugins, sig_dirs, collection_dirs, core_root, true)
    }

    /// [`Self::load_for_project_core`] with each plugin paired with whether
    /// its Ruby side loads on the reference: `true` for a `plugins:` entry,
    /// `false` for an ADR-72 gem overlay, which is RBS only. The flag matters
    /// only when the plugin's file stands down (issue #170): then the
    /// selectors its Ruby `dynamic_return` rules still answer stay known
    /// ([`crate::plugins::BundledPlugin::ruby_tier_rbs`]).
    pub fn load_for_project_deferred(
        plugins: &[(&crate::plugins::BundledPlugin, bool)],
        sig_dirs: &[PathBuf],
        collection_dirs: &[PathBuf],
        core_root: Option<&std::path::Path>,
        quarantine_uses: bool,
    ) -> Self {
        // 1) Resolve the core source (override dir, else embedded), folding into a
        //    fresh builder — the SAME logic [`Self::load`] previously inlined.
        let mut builder = Builder::default();
        let mut source = RbsSource::Embedded;
        if let Some(dir) = core_root {
            builder.core_health = Some(Box::default());
            let mut found = Vec::new();
            glob_rbs(dir, &mut found);
            found.sort();
            let sources: Vec<(Option<conformance::Origin>, &'static str, bool)> = found
                .iter()
                .filter_map(|f| std::fs::read_to_string(f).ok())
                .map(|code| (None, intern(&code), false))
                .collect();
            ingest_group(&mut builder, sources.into_iter());
            // The supplied core must be closed on its own: every type its
            // signatures name and every superclass / mixin it writes must be
            // declared by the core itself. Otherwise the reference builds
            // those types from stdlib / overlay reopens alone (or not at all)
            // and fails in ways not modelled class by class here
            // (`UnknownMethodAliasError` without `regexp.rbs`, overloads with
            // no original without `module.rbs`, everything without
            // `class.rbs`). Checked now, before stdlib and overlay load, so
            // the env holds the core alone. rbs 3.4 / 3.10 / 4.2 cores pass.
            let gap = builder.core_health_failures_open();
            ingest_group(
                &mut builder,
                EMBEDDED_RBS
                    .iter()
                    .filter(|(n, _)| !is_overlay(n) && !n.starts_with("core/"))
                    .chain(EMBEDDED_RBS.iter().filter(|(n, _)| is_overlay(n)))
                    .map(|(n, c)| (None, *c, embedded_outside_core(n))),
            );
            if let Some(h) = builder.core_health.as_deref_mut() {
                h.core_gap = gap;
            }
            source = RbsSource::Override(dir.display().to_string());
        } else if let Ok(dir) = std::env::var("RIGOR_RBS_CORE_DIR") {
            let dir = PathBuf::from(dir);
            if Self::ingest_dir_into(&mut builder, &dir) {
                source = RbsSource::Override(dir.display().to_string());
            }
            // Override set but unusable (absent / nothing parsed): fall through
            // to the embedded default rather than failing.
        }
        if source == RbsSource::Embedded {
            ingest_embedded(&mut builder);
        }

        // 2) Ingest each bundled plugin's RBS on top of whichever core source was
        //    used. The reopen-union merge handles classes already present.
        //    Upstream v0.4.7 (#2424): a plugin member the project's own sig
        //    declares stands down — collect those keys from a scratch ingest
        //    of `sig_dirs` (collection dirs are not the project's own).
        if !plugins.is_empty() && !sig_dirs.is_empty() {
            let mut scratch = Builder { member_phase: MemberPhase::Project, ..Builder::default() };
            // The reference plans the deferred plugin files BEFORE
            // `UnresolvableUseClauses.prepare` unloads a wildcard-`use` file,
            // so a later-quarantined file's members still stood the plugin's
            // down; keep that pre-quarantine view for the stand-down set.
            ingest_project_dirs(&mut scratch, sig_dirs, &[], false);
            builder.plugin_standdowns = scratch.project_member_keys;
        }
        builder.member_phase = MemberPhase::Plugin;
        // Issue #170 — `RbsLoader.add_deferred_signatures`: a plugin's (and an
        // ADR-72 overlay's) files load AFTER the project's and the
        // dependencies' signatures, and a file that declares a class some
        // earlier source already declares at a DIFFERENT generic arity
        // (`generic_arity_conflict`, against that class's FIRST declaration)
        // stands down WHOLE (#610's file granularity). The port ingests
        // plugins before the project, so the project's first arities are read
        // ahead from its files.
        let project_arities = if plugins.is_empty() {
            HashMap::new()
        } else {
            project_first_arities(sig_dirs, collection_dirs)
        };
        let mut accepted: HashMap<&'static str, usize> = HashMap::new();
        // All plugin files resolve their names against ONE complete name set
        // (core + every plugin), exactly as the project group does.
        let mut plugin_sources: Vec<(Option<conformance::Origin>, &'static str, bool)> = Vec::new();
        for (plugin, ruby_side) in plugins {
            for (name, contents) in plugin.rbs {
                let declared = declared_arities(contents);
                let first = |q: &str| {
                    builder
                        .qualified
                        .get(q)
                        .and_then(|e| e.decl_type_params.first().copied())
                        .or_else(|| project_arities.get(q).copied())
                        .or_else(|| accepted.get(q).copied())
                };
                let conflict = declared
                    .iter()
                    .any(|&(q, arity, is_class)| is_class && first(q).is_some_and(|e| e != arity));
                if conflict {
                    // The Ruby side's `dynamic_return` rules still answer
                    // their selectors on the reference.
                    if let (true, Some(rbs)) = (*ruby_side, plugin.ruby_tier_rbs) {
                        let key = intern(&format!("plugin:{}:ruby-tier", plugin.id));
                        plugin_sources.push((Some(conformance::Origin::Plugin(key)), rbs, true));
                    }
                    continue;
                }
                for (q, arity, _) in declared {
                    accepted.entry(q).or_insert(arity);
                }
                let key = intern(&format!("plugin:{}:{name}", plugin.id));
                plugin_sources.push((Some(conformance::Origin::Plugin(key)), *contents, true));
            }
        }
        ingest_group(&mut builder, plugin_sources.into_iter());

        // 3) Ingest the project's own `sig/` RBS on top of core + plugin
        //    (ADR-0033). Same parser, same reopen-union merge. Snapshot the
        //    class keyset first so the names the project sig INTRODUCES (vs
        //    reopens of an already-bundled class) are recorded as project-sig
        //    provenance — the witnessing gate for `X.new` typos.
        let pre_sig: HashSet<&'static str> = builder.classes.keys().copied().collect();
        let pre_sig_qualified: HashSet<&'static str> =
            builder.qualified.keys().copied().collect();
        builder.member_phase = MemberPhase::Project;
        ingest_project_dirs(&mut builder, sig_dirs, collection_dirs, quarantine_uses);
        builder.member_phase = MemberPhase::Bundled;
        // rigor-rs#482: a reopen still pending after the project phase
        // continues an INHERITED original (RBS checks `definition.methods`,
        // which holds every ancestor's member) or none at all. A project
        // reopen with none fails the class's build on the reference.
        let project_overloads = std::mem::take(&mut builder.project_overloads);
        let unresolved = builder.resolve_inherited_overloads();
        let mut soft_overloads: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        for (qual, name, single) in project_overloads {
            if unresolved.contains(&(qual, name, single)) {
                let soft_module = !single
                    && builder.qualified.get(qual).is_some_and(|e| e.is_module);
                if soft_module {
                    // A module's own instance build fails on the overloading-only
                    // member, but its `define_instance` contribution can still
                    // build inside an includer/extender whose earlier layer
                    // supplies the original. Keep the declaration tables and
                    // validate every user's context after `finish` (rigor-rs#1368).
                    let methods = soft_overloads.entry(qual).or_default();
                    if !methods.contains(&name) {
                        methods.push(name);
                    }
                } else {
                    builder.dup_unbuildable.insert((qual, single));
                }
                builder
                    .definition_tracking
                    .invalid_overload_keys
                    .insert((qual, name, single));
            }
        }
        // Issue #168: stub the project-declared references the reference's
        // `stub_missing_referenced_types` fixes up — BEFORE the structural
        // build-failure checks and `finish`, so the synthesized names join the
        // same maps a written decl would (and the project-sig snapshots above
        // already exclude them). rigor-rs#1347: the mixin check in
        // `structural_build_failures` must see these stubs, matching the
        // reference where `include CoreExt` builds when only `module
        // CoreExt::Sym` is declared.
        let project_sig_classes: HashSet<&'static str> = builder
            .classes
            .keys()
            .copied()
            .filter(|k| !pre_sig.contains(k))
            .collect();
        let qualified_project_sig_classes: HashSet<&'static str> = builder
            .qualified
            .keys()
            .copied()
            .filter(|k| !pre_sig_qualified.contains(k))
            .collect();
        synthesize_missing_referenced_types(&mut builder, &qualified_project_sig_classes);
        // rigor-rs#1105: superclass mismatch, duplicated variables, invalid
        // type applications and unknown alias originals fail the class's
        // definition build on the reference too.
        for (qual, singleton) in builder.structural_build_failures() {
            builder.dup_unbuildable.insert((qual, singleton));
        }
        // rigor-rs#493 item 12: a class/module re-declared with a DIFFERENT
        // type-parameter count fails its own definition build
        // (`GenericParameterMismatchError`) — and, ONE hop out, every class
        // whose member-level signatures name it (`Array#to_h -> Hash[K, V]`
        // fails `Array` under a bare `class Hash`). It does NOT chain:
        // `String#split -> Array[String]` keeps `String` buildable when only
        // `Hash` mismatched (probed: `s.nope` still fires there). A bare
        // `class Array` mismatches `Array` and fails nearly everything,
        // matching the reference's `s.nope`-silent run.
        let mut nil_marks: HashSet<(&'static str, bool)> = HashSet::new();
        let mismatched: HashSet<&'static str> = builder
            .qualified
            .iter()
            .filter(|(_, entry)| entry.decl_type_params.len() > 1)
            .map(|(&q, _)| q)
            .collect();
        if !mismatched.is_empty() {
            let mut fails = mismatched.clone();
            for (&q, entry) in &builder.qualified {
                if fails.contains(q) {
                    continue;
                }
                let hits = entry.instance_member_refs.iter().any(|n| {
                    entry
                        .member_ctxs
                        .iter()
                        .chain(std::iter::once(&Vec::new()))
                        .any(|ctx| {
                            builder
                                .resolve_type_name_rbs(n, ctx)
                                .is_some_and(|t| mismatched.contains(t))
                        })
                });
                if hits {
                    fails.insert(q);
                }
            }
            // …but the nil def DOES chain down the links that keep a
            // definition build alive (measured on the oracle):
            //   * `Sub < Failed` fails (and `E < Sub` transitively) — a class
            //     superclass link needs the superclass's def to exist.
            //   * `module M : Hash` fails on its OWN self-type clause, and a
            //     `class C; include M` fails with it — the mixin self-type
            //     must satisfy a real def.
            //   * `C include MF` (a def-nil module with NO self-type) does
            //     NOT fail `C` — `c.zork` fires.
            //   * `Integer` walks a nil `Kernel` mixin — `i.wut` fires.
            loop {
                let mut grew = false;
                for (&q, entry) in &builder.qualified {
                    if fails.contains(q) {
                        continue;
                    }
                    let resolve = |w: &str, ctx: &Vec<&'static str>| {
                        builder.resolve_type_name_rbs(w, ctx)
                    };
                    let self_type_fails = |e: &ClassEntry| {
                        e.self_types_written.iter().any(|(sw, sctx)| {
                            resolve(sw, sctx).is_some_and(|t| fails.contains(t))
                        })
                    };
                    let super_fails = entry
                        .superclass_written
                        .as_ref()
                        .is_some_and(|(w, ctx)| {
                            resolve(w, ctx).is_some_and(|t| fails.contains(t))
                        });
                    let own_self_fails = self_type_fails(entry);
                    let mixin_self_fails = entry
                        .includes_written
                        .iter()
                        .chain(&entry.prepends_written)
                        .any(|(w, ctx)| {
                            resolve(w, ctx)
                                .and_then(|m| builder.qualified.get(m))
                                .is_some_and(self_type_fails)
                        });
                    if super_fails || own_self_fails || mixin_self_fails {
                        fails.insert(q);
                        grew = true;
                    }
                }
                if !grew {
                    break;
                }
            }
            // The mark rides the `_def_nil` channel, NOT the plain
            // `dup_unbuildable` blank: a param-mismatch failure leaves the
            // class's own def nil while DESCENDANTS still build (Integer
            // walks a nil Kernel — `i.wut` still fires). Both sides ride
            // (`Kernel.zork` and `Array.zork` are oracle-silent too).
            for &q in &fails {
                nil_marks.insert((q, false));
                nil_marks.insert((q, true));
                builder.dup_unbuildable.insert((q, false));
            }
        }
        // An instance-side build failure takes the singleton side with it on
        // the reference (probed for a duplicate member and for an overloading
        // reopen with no original: `Foo.ok.zork` and `Foo.zork` are silent);
        // a singleton-side failure leaves the instance side alone.
        // rigor-rs#494: the failure's reach is the whole ancestor CLOSURE —
        // `build_singleton` builds the instance definition first, so a cyclic
        // chain or an included module whose own build fails
        // (`RecursiveAncestorError`, an `InvalidOverloadMethodError` on the
        // mixin) silences `UsesM.zork` / `Inc.nosuch` exactly the way a
        // direct duplicate does. `health_failed` closes over the resolved
        // superclass/include/prepend links — a cycle or an unresolvable link
        // fails, matching the reference's `Dynamic[top]` read. The instance
        // side needs no flag here: dispatch already declines these classes
        // (`qualified_ancestors` reports the chain incomplete), so only the
        // singleton twin joins the blanking set.
        let mut dup_unbuildable = std::mem::take(&mut builder.dup_unbuildable);
        let instance_failed: std::collections::HashSet<&'static str> = dup_unbuildable
            .iter()
            .filter(|&&(_, single)| !single)
            .map(|&(q, _)| q)
            .collect();
        {
            let mut memo: HashMap<&'static str, bool> = HashMap::new();
            let mut stack: HashSet<&'static str> = HashSet::new();
            let keys: Vec<&'static str> = builder.qualified.keys().copied().collect();
            for key in keys {
                builder.health_failed(key, &instance_failed, &mut memo, &mut stack);
            }
            let instance_failed_all: HashSet<&'static str> = memo
                .iter()
                .filter(|&(_, failed)| *failed)
                .map(|(&q, _)| q)
                .collect();
            dup_unbuildable.extend(instance_failed_all.iter().map(|&q| (q, true)));
            // rigor-rs#1336: a HARD instance failure also fails every class
            // whose superclass / include / prepend / self-type link reaches it
            // (RBS `build_instance` raises on the failed ancestor), while a
            // `_def_nil` ancestor keeps its descendants buildable. Those
            // descendants must blank their own signature tables too: a core
            // reopen's subclass otherwise still answers its own methods' returns.
            let hard_instance_failed: HashSet<&'static str> = if instance_failed.is_empty() {
                HashSet::new()
            } else {
                let nil_def_instances: HashSet<&'static str> = nil_marks
                    .iter()
                    .filter(|&&(_, single)| !single)
                    .map(|&(q, _)| q)
                    .collect();
                let mut hard: HashSet<&'static str> = instance_failed
                    .iter()
                    .filter(|q| !nil_def_instances.contains(**q))
                    .copied()
                    .collect();
                if !hard.is_empty() {
                    loop {
                        let mut grew = false;
                        for &q in builder.qualified.keys() {
                            if hard.contains(q) || nil_def_instances.contains(q) {
                                continue;
                            }
                            let failed = builder.health_failure_links(q).into_iter().any(|l| {
                                l.is_some_and(|target| hard.contains(target))
                            });
                            if failed {
                                hard.insert(q);
                                grew = true;
                            }
                        }
                        if !grew {
                            break;
                        }
                    }
                }
                hard
            };
            for &q in &hard_instance_failed {
                dup_unbuildable.insert((q, false));
                dup_unbuildable.insert((q, true));
            }
            // rigor-rs#1336: singleton-side failures also travel down the
            // superclass chain and across `extend` edges from an
            // instance-failed module (`extend M` folds M's instance
            // definition into the extender's singleton).
            if !dup_unbuildable.is_empty() || !hard_instance_failed.is_empty() {
                builder.propagate_singleton_build_failures(
                    &mut dup_unbuildable,
                    &hard_instance_failed,
                );
            }
        }
        // rigor-rs#1278: alias-original failures are already per definition
        // (an includer/extender that supplies the original builds), so they
        // are marked softly after the hard blanking: the receiver declines,
        // but its declaration tables stay available to rescued includers.
        let alias_failed_instance =
            builder.definition_tracking.alias_failed_instance.clone();
        let alias_failed_singleton =
            builder.definition_tracking.alias_failed_singleton.clone();
        // Issue #129: the capability-role catalogue goes in AFTER the project's
        // own signatures, per declaration (conformance table only).
        builder.conformance.ingest_capability_roles();
        let conformance = std::mem::take(&mut builder.conformance).finish();
        let stats_unattributed_classes = std::mem::take(&mut builder.stats_unattributed_classes);

        // rigor-rs#1320: a project reopen of a pre-existing class that names a
        // type nothing provides fails its definition build (`NoTypeFoundError`)
        // on the reference — the stub pass only stubs project-primary classes.
        let unresolved_failures =
            builder.unresolved_project_type_failures(&qualified_project_sig_classes);
        if !unresolved_failures.instance_classes.is_empty() {
            let direct: HashSet<&'static str> =
                unresolved_failures.instance_classes.iter().copied().collect();
            let mut memo: HashMap<&'static str, bool> = HashMap::new();
            let mut stack: HashSet<&'static str> = HashSet::new();
            let keys: Vec<&'static str> = builder.qualified.keys().copied().collect();
            for key in keys {
                builder.health_failed(key, &direct, &mut memo, &mut stack);
            }
            for (q, failed) in memo {
                if failed {
                    dup_unbuildable.insert((q, false));
                    dup_unbuildable.insert((q, true));
                }
            }
        }
        // rigor-rs#1347: a singleton-only unresolved `extend` type argument
        // (`extend GG[Unkn]`) also fails the singleton build of every class
        // that inherits the failed singleton down the superclass chain, so
        // `Sub.u` reads `Dynamic[top]` on the reference too.
        if !unresolved_failures.singleton_only.is_empty() {
            for &name in &unresolved_failures.singleton_only {
                dup_unbuildable.insert((name, true));
            }
            let no_instance_failures: HashSet<&'static str> = HashSet::new();
            builder.propagate_singleton_build_failures(
                &mut dup_unbuildable,
                &no_instance_failures,
            );
        }
        // Upstream v0.4.7 (#2517): a supplied core can leave classes the
        // reference fails to build (`rbs.coverage.definition-build-failed`);
        // decline them like an unbuildable definition, both sides.
        let core_failures = builder.core_health_failures();
        let mut definition_tracking = std::mem::take(&mut builder.definition_tracking);
        let parse_quarantined = std::mem::take(&mut builder.parse_quarantined);
        let collision_quarantined = std::mem::take(&mut builder.collision_quarantined);
        let quarantine_incomplete = builder.quarantine_incomplete;
        let mut quarantined_signatures: Vec<QuarantinedSignature> = Vec::new();
        for (path, note) in parse_quarantined {
            quarantined_signatures.push(QuarantinedSignature { path, note });
        }
        for (path, note) in collision_quarantined {
            if !quarantined_signatures.iter().any(|q| q.path == path) {
                quarantined_signatures.push(QuarantinedSignature { path, note });
            }
        }

        let (
            mut classes,
            toplevel_classes,
            type_alias_defs,
            type_alias_params,
            interface_method_names,
            interface_members,
            mut qualified,
            short_to_qualified,
            object_constants,
            constant_types,
            type_names,
            synthesized_type_names,
            project_authored_interfaces,
        ) = builder.finish();
        // 4) Neutralise the classes whose definition the REFERENCE cannot build
        //    (see `UNBUILDABLE_DEFINITIONS`). Applied LAST, after project `sig/`
        //    and plugins: the reference's collision is in its bundled load set, so
        //    a project reopening one of these classes does not repair the build
        //    there either — it still resolves `Dynamic[Top]`.
        mark_unbuildable_definitions(&mut classes, &mut qualified);
        // A project-phase member that redeclares another declaration's key
        // fails that side's build (`DuplicatedMethodDefinitionError`); the
        // class reads `Dynamic[top]` in the reference. Same neutralisation.
        for name in core_failures {
            if let Some(entry) = qualified.get_mut(name) {
                blank_unbuildable(entry, true, true);
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    blank_unbuildable(entry, true, true);
                }
            }
        }
        for (name, singleton) in dup_unbuildable {
            let nil = nil_marks.contains(&(name, singleton));
            if let Some(entry) = qualified.get_mut(name) {
                blank_unbuildable(entry, !singleton, singleton);
                if nil {
                    if singleton {
                        entry.singleton_def_nil = true;
                    } else {
                        entry.instance_def_nil = true;
                    }
                }
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    blank_unbuildable(entry, !singleton, singleton);
                    if nil {
                        if singleton {
                            entry.singleton_def_nil = true;
                        } else {
                            entry.instance_def_nil = true;
                        }
                    }
                }
            }
        }
        for &name in &alias_failed_instance {
            let mark = |entry: &mut ClassEntry| mark_alias_only(entry, true, true);
            if let Some(entry) = qualified.get_mut(name) {
                mark(entry);
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    mark(entry);
                }
            }
        }
        for &name in &alias_failed_singleton {
            let mark = |entry: &mut ClassEntry| mark_alias_only(entry, false, true);
            if let Some(entry) = qualified.get_mut(name) {
                mark(entry);
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    mark(entry);
                }
            }
        }
        // rigor-rs#1320: a module's own instance definition fails on the
        // reference, but its `define_instance` contribution to includers and
        // extenders still builds — keep its tables and mark it soft
        // (`instance_def_nil`) so ancestor walks continue through it; its
        // singleton build fails with the instance build.
        for name in unresolved_failures.instance_modules {
            let apply = |entry: &mut ClassEntry| {
                entry.instance_unbuildable = true;
                entry.instance_def_nil = true;
                blank_unbuildable(entry, false, true);
            };
            if let Some(entry) = qualified.get_mut(name) {
                apply(entry);
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    apply(entry);
                }
            }
        }
        // An unresolved `extend` type argument fails only the singleton build.
        for name in unresolved_failures.singleton_only {
            if let Some(entry) = qualified.get_mut(name) {
                blank_unbuildable(entry, false, true);
            }
            if !name.contains("::") {
                if let Some(entry) = classes.get_mut(name) {
                    blank_unbuildable(entry, false, true);
                }
            }
        }
        let core_stdlib_classes = core_stdlib_classes_for(&source, core_root);
        if !classes.is_empty() {
            let mut data = Self {
                source,
                max_class_key_len: classes.keys().map(|k| k.len()).max().unwrap_or(0),
                max_toplevel_key_len: toplevel_classes.iter().map(|k| k.len()).max().unwrap_or(0),
                max_qualified_key_len: qualified.keys().map(|k| k.len()).max().unwrap_or(0),
                classes,
                toplevel_classes,
                project_sig_classes,
                qualified_project_sig_classes,
                core_stdlib_classes,
                stats_unattributed_classes,
                type_alias_defs,
                type_alias_params,
                interface_method_names,
                interface_members,
                project_authored_interfaces,
                qualified,
                short_to_qualified,
                object_constants,
                constant_types,
                type_names,
                synthesized_type_names,
                conformance,
                definition_build_facts: DefinitionBuildFacts::default(),
                quarantined_signatures,
                quarantine_incomplete,
                ancestors_memo: Mutex::new(HashMap::new()),
                method_memo: Mutex::new(HashMap::new()),
                extended_surface_memo: Mutex::default(),
                open_receivers: plugins
                    .iter()
                    .flat_map(|(p, _)| p.open_receivers.iter().copied())
                    .collect(),
                receiver_surface_memo: Mutex::new(HashMap::new()),
            };
            if !soft_overloads.is_empty() {
                data.apply_soft_overload_failures(&soft_overloads, &mut definition_tracking);
            }
            data.definition_build_facts = data.compute_definition_build_facts(&definition_tracking);
            return data;
        }
        // Fallback: nothing parsed (shouldn't happen) ⇒ hardcoded stub. The stub
        // carries no plugin selectors, which stays conservative (zero-FP).
        Self::stub()
    }

    /// The runtime-filesystem ingest path (the `RIGOR_RBS_CORE_DIR` override):
    /// fold the WHOLE `dir` plus the `DEFAULT_LIBRARIES` stdlib closure rooted at
    /// `<dir>/../stdlib` INTO `builder`. Returns `true` when the dir exists and
    /// something parsed (so the caller knows the override is usable), `false` when
    /// the dir is absent or nothing parsed (caller then falls back to the embedded
    /// default). Folding into a passed-in builder (rather than building `Self`)
    /// lets [`Self::load_with_plugins`] ingest plugin RBS on top of the SAME
    /// builder. This is the same core/stdlib logic the default previously ran.
    fn ingest_dir_into(builder: &mut Builder, dir: &std::path::Path) -> bool {
        if !dir.is_dir() {
            return false;
        }

        // The whole override set is gathered FIRST and ingested as one
        // [`ingest_group`] — the reference resolves every loaded source's
        // names against the complete env, so a forward reference across
        // files resolves here too (rigor-rs#811). Gather order is ingest
        // order, unchanged: core dir, then the stdlib closure, overlay last.
        let mut sources: Vec<(Option<conformance::Origin>, &'static str, bool)> = Vec::new();

        // 1) The WHOLE core dir (~62 files), not a curated subset — so every
        //    core class + its full ancestor chain is loaded.
        collect_rbs_sources(dir, &mut sources, &|_| false);

        // 2) The DEFAULT_LIBRARIES stdlib set, rooted at `<core>/../stdlib`,
        //    transitively closed over each lib's `manifest.yaml` deps (the
        //    reference resolves these — e.g. `yaml` ⇒ `psych` ships the
        //    `Object#to_yaml` reopen, `csv` ⇒ `stringio`). Each lib is
        //    `stdlib/<lib>/0/*.rbs`; an absent lib (e.g. `prism`/`rbs`, or a
        //    dep like `socket` not in this tree) is skipped silently.
        if let Some(root) = dir.parent() {
            let stdlib = root.join("stdlib");
            let mut loaded: HashSet<String> = HashSet::new();
            let mut queue: Vec<String> =
                DEFAULT_LIBRARIES.iter().map(|s| s.to_string()).collect();
            while let Some(lib) = queue.pop() {
                if !loaded.insert(lib.clone()) {
                    continue;
                }
                let lib_dir = stdlib.join(&lib).join("0");
                if !lib_dir.is_dir() {
                    continue; // ships RBS elsewhere / not in this tree ⇒ skip.
                }
                collect_rbs_sources(&lib_dir, &mut sources, &|_| false);
                // Enqueue manifest dependencies (transitive closure).
                for dep in manifest_deps(&lib_dir.join("manifest.yaml")) {
                    if !loaded.contains(&dep) {
                        queue.push(dep);
                    }
                }
            }
        }

        // 3) The rigor-owned overlay tree (`<root>/overlay/**`), loaded LAST for
        //    the same reason the embedded path loads it last: it only fills holes
        //    upstream RBS leaves, so upstream must win on any conflict. Keeping
        //    the override seam in step with the embedded default is what stops a
        //    `RIGOR_RBS_CORE_DIR` refresh from silently re-opening the
        //    `DidYouMean.formatter` class of false positive.
        if let Some(root) = dir.parent() {
            let overlay = root.join("overlay");
            collect_rbs_sources(&overlay, &mut sources, &|p| {
                !p.strip_prefix(&overlay)
                    .ok()
                    .is_some_and(|rel| rel.starts_with("core_overlay"))
            });
        }

        ingest_group(builder, sources.into_iter());

        // "Usable" means the core dir yielded at least one class. The builder may
        // already hold classes from a prior fold, but the override is only ever
        // ingested into a FRESH builder, so non-empty ⇒ this dir parsed.
        !builder.classes.is_empty()
    }

    /// Whether the class is in the loaded set. A name longer than every
    /// registered key cannot be present — checked BEFORE hashing so a
    /// pathologically long `ConstantRead` name (rigor-rs#657) stays O(1).
    pub fn knows_class(&self, class_name: &str) -> bool {
        class_name.len() <= self.max_class_key_len && self.classes.contains_key(class_name)
    }


    /// Whether `class_name` was declared at GENUINE top level (empty namespace)
    /// in at least one RBS declaration. Conservative companion to
    /// [`Self::knows_class`]: returns `true` ONLY for names that genuinely have a
    /// top-level declaration. A name that exists in the index solely because a
    /// namespaced/nested decl (`class Process::Status`) was registered by its
    /// short key (`"Status"`) returns `false`, so a project class sharing that
    /// short name is not falsely resolved to the namespaced stdlib class
    /// (defect 2). Instance-method behavior and `knows_class` are unchanged.
    pub fn knows_toplevel_class(&self, class_name: &str) -> bool {
        class_name.len() <= self.max_toplevel_key_len
            && self.toplevel_classes.contains(class_name)
    }

    /// ADR-0042 Slice 1: whether `qname` (a fully qualified name like
    /// `"ERB::Util"`) is in the qualified registry. Unlike [`Self::knows_class`],
    /// this does NOT collapse `ERB::Util` and `CGI::Util` onto a shared short
    /// key — each qualified name is its own entry. This is the Slice-2 seam;
    /// no existing rule calls it yet.
    pub fn knows_qualified_class(&self, qname: &str) -> bool {
        qname.len() <= self.max_qualified_key_len && self.qualified.contains_key(qname)
    }

    /// ADR-0042 Slice 1: resolve a bare short name to its qualified key, but
    /// ONLY when unambiguous — i.e. exactly one qualified key shares that leaf.
    /// Returns `None` when the short name is unknown OR ambiguous (2+
    /// qualified keys share it, e.g. `"Util"` ⇒ both `ERB::Util` and
    /// `CGI::Util`): the ambiguity-collapses-to-nothing rule, so an ambiguous
    /// short name is never silently resolved to the wrong one. This is the
    /// Slice-2 seam; no existing rule calls it yet.
    pub fn resolve_short_unambiguous(&self, short: &str) -> Option<&'static str> {
        match self.short_to_qualified.get(short) {
            Some(quals) if quals.len() == 1 => Some(quals[0]),
            _ => None,
        }
    }

    /// ADR-0042 Slice 1: whether the qualified class/module `qname` declares
    /// `method` as a SINGLETON (class) method, checking ONLY that entry's own
    /// `singleton_methods` — NO ancestor-chain walk (Slice 2 owns full
    /// resolution over the qualified registry). `false` for an unknown
    /// `qname`. This is the Slice-2 seam; no existing rule calls it yet.
    pub fn qualified_declares_singleton(&self, qname: &str, method: &str) -> bool {
        self.qualified
            .get(qname)
            .is_some_and(|entry| entry.singleton_methods.contains_key(method))
    }

    /// Whether `class_name`'s OWN RBS entry — short-key or qualified —
    /// declares `method` as a singleton (`def self.x`), with NO
    /// ancestor-chain walk. Mirrors the reference's
    /// `rbs_declared_on_class?(method_definition(name, m, :singleton), name)`
    /// own-class question (`singleton_self_answers?`'s RBS arm).
    pub fn singleton_declared_own(&self, class_name: &str, method: &str) -> bool {
        self.classes
            .get(class_name)
            .is_some_and(|entry| entry.singleton_methods.contains_key(method))
            || self.qualified_declares_singleton(class_name, method)
    }

    /// ADR-0042 Slice 1: the instance-method twin of
    /// [`Self::qualified_declares_singleton`] — checks ONLY the qualified
    /// entry's own `methods`, no ancestor-chain walk. `false` for an unknown
    /// `qname`. This is the Slice-2 seam; no existing rule calls it yet.
    pub fn qualified_declares_instance(&self, qname: &str, method: &str) -> bool {
        self.qualified
            .get(qname)
            .is_some_and(|entry| entry.methods.contains_key(method))
    }

    /// rigor-rs#288: whether `class_name`'s OWN RBS entry — short-key or
    /// qualified — declares the instance method `method` (its `methods`
    /// table, any visibility), with NO ancestor-chain walk. The instance
    /// twin of [`Self::singleton_declared_own`], read by the upstream #2792
    /// `rbs_missing_hook?` port.
    pub fn instance_declared_own(&self, class_name: &str, method: &str) -> bool {
        self.classes
            .get(class_name)
            .is_some_and(|entry| entry.methods.contains_key(method))
            || self.qualified_declares_instance(class_name, method)
    }

    /// ADR-0042 Slice 2: the qualified-registry analogue of
    /// [`Self::class_has_singleton_method`] for a namespaced receiver
    /// (`ERB::Util.html_escape`, `Resolv::DNS::Resource::IN::A.bogus` —
    /// rigor-rs#908). The surface is the qualified singleton SUPERCLASS chain
    /// (own `def self.x` + `attr_* self.x` + `extend`ed modules' instance
    /// methods + singleton aliases, INHERITED down `superclass_written` /
    /// `resolve_written_ref` — a MODULE's chain is just itself) PLUS the
    /// base-object surface (`Class`/`Module`/`Object`/`Kernel`/`BasicObject`,
    /// reused verbatim). Absence (`false`) is witnessed ONLY when the whole
    /// surface is known: the chain unwound completely, every `extend` target
    /// resolved to a complete instance surface, and all five base classes
    /// loaded. Any truncation ⇒ `true` (conservative silent, never a false
    /// positive — the measured hazard behind the old class bail: inherited
    /// class methods judged absent, 36 `singleton(Gem::Specification)` FPs on
    /// dependabot-core when Slice 2 skipped the walk).
    fn qualified_class_has_singleton_method(&self, qname: &str, method: &str) -> bool {
        if self.singleton_receiver_failed(qname) {
            return true;
        }
        let Some(entry) = self.qualified.get(qname) else {
            return true; // unknown ⇒ silent
        };
        // See `qualified_class_has_method`, singleton side: an unbuildable
        // singleton definition has no known surface, and its emptied tables must
        // not read as proven-absent.
        if entry.singleton_unbuildable {
            return true;
        }
        let (chain, mut complete) = self.qualified_singleton_chain(qname);
        // Presence: own + inherited singleton surface down the chain — direct
        // `def self.x`, singleton attr members, `extend`ed modules' instance
        // methods, and singleton aliases resolving over the same surface.
        if self.qualified_singleton_on_chain(&chain, method, 0) {
            return true;
        }
        // Completeness the presence walk cannot report: an `extend`ed module
        // that does not resolve, or whose instance surface is itself
        // truncated/unbuildable, leaves the surface unknown.
        for &anc in &chain {
            if let Some(entry) = self.qualified.get(anc) {
                for (w, ctx) in &entry.extends_written {
                    if !self.extend_surface_complete(w, ctx) {
                        complete = false;
                    }
                }
            }
        }
        // The base-object surface (shared with the short-key path).
        let (bases_found, bases_loaded) =
            self.singleton_bases_lookup(method, self.receiver_is_module(qname));
        if bases_found {
            return true;
        }
        // Witness absence only when the whole surface is known.
        if complete && bases_loaded {
            return false;
        }
        true
    }

    /// Whether `method` is on the class-object surface across a QUALIFIED
    /// singleton `chain` (each entry's own `def self.x` / `attr_* self.x` /
    /// `extend`ed instance methods / singleton aliases). Existence-only, the
    /// qualified twin of [`Self::singleton_on_chain`]; completeness is the
    /// caller's separate concern ([`Self::qualified_singleton_chain`] and
    /// [`Self::extend_surface_complete`]).
    fn qualified_singleton_on_chain(
        &self,
        chain: &[&'static str],
        method: &str,
        depth: usize,
    ) -> bool {
        // (1) a direct singleton method or singleton attr member on any entry.
        for &anc in chain {
            if let Some(entry) = self.qualified.get(anc) {
                if entry.singleton_methods.contains_key(method)
                    || entry.singleton_attr_methods.contains(method)
                {
                    return true;
                }
            }
        }
        // (2) an `extend`ed module's INSTANCE method anywhere on the chain —
        //     `extend M` folds M's instance methods into the class object, and
        //     the fold is inherited down the superclass chain.
        for &anc in chain {
            if let Some(entry) = self.qualified.get(anc) {
                for (w, ctx) in &entry.extends_written {
                    if self.extend_surface_has_instance(w, ctx, method) {
                        return true;
                    }
                }
            }
        }
        // (3) a singleton alias `method -> old`, resolved over the same chain
        //     plus the base-object surface (`alias self.compile self.new`,
        //     where `new` is `Class#new`). Bounded against alias cycles.
        if depth >= 16 {
            return false;
        }
        for &anc in chain {
            if let Some(entry) = self.qualified.get(anc) {
                if let Some(&old) = entry.singleton_aliases.get(method) {
                    let receiver_is_module = chain
                        .first()
                        .and_then(|k| self.qualified.get(k))
                        .is_some_and(|e| e.is_module);
                    if self.qualified_singleton_on_chain(chain, old, depth + 1)
                        || self.singleton_bases_lookup(old, receiver_is_module).0
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// rigor-rs#1223: the instance surface an `extend`ed module contributes to
    /// the extender's singleton definition. RBS's `build_singleton0` folds
    /// each extended module through `define_instance`, which:
    /// 1. imports its included modules' surfaces,
    /// 2. imports its own methods/attributes/aliases — an alias original
    ///    resolves through the module's own members, earlier imports, or the
    ///    module's SELF-TYPE methods (`self_type_methods`), and
    /// 3. imports its prepended modules' surfaces.
    ///
    /// A self-type method is NOT itself imported into the extender; only an
    /// alias declared inside the extended module may resolve through it.
    /// Unresolvable self-type links answer present (decline), mirroring the
    /// other conservative surface walks.
    fn qualified_extended_module_surface_has(
        &self,
        qname: &'static str,
        method: &str,
    ) -> bool {
        let mut memo = self.extended_surface_memo.lock().unwrap();
        match self.qualified_define_instance_surface(qname, &mut memo) {
            Some(surface) => surface.contains(method),
            None => true,
        }
    }

    fn qualified_define_instance_surface(
        &self,
        qname: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (true, qname);
        if let Some(cached) = memo.define_instance.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::DefineInstance, true, qname);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.qualified.get(qname) else {
            memo.stack.remove(&stack_key);
            let out = Some(Arc::default());
            memo.define_instance.insert(key, out.clone());
            return out;
        };
        let mut imported: HashSet<&'static str> = HashSet::new();
        let mut uncertain = false;
        // `define_instance` walks included modules before importing the
        // module's own members. An included interface contributes its flattened
        // method names (the port keeps those keyed by leaf; `None` = unknown or
        // unbuildable include graph, so the module's surface is uncertain).
        for (w, ctx) in &entry.includes_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                match self.interface_method_names.get(leaf) {
                    Some(names) => imported.extend(names.iter().copied()),
                    None => uncertain = true,
                }
                continue;
            }
            if let Some(k) = self.resolve_written_ref(w, ctx) {
                if self.qualified.get(k).is_some_and(|e| e.is_module) {
                    match self.qualified_define_instance_surface(k, memo) {
                        Some(surface) => imported.extend(surface.iter().copied()),
                        None => uncertain = true,
                    }
                }
            }
        }
        let self_type = match self.qualified_module_self_type_surface(qname, memo) {
            Some(surface) => surface,
            None => {
                uncertain = true;
                Arc::default()
            }
        };
        let mut own: HashSet<&'static str> = HashSet::new();
        own.extend(entry.methods.keys().copied());
        own.extend(entry.attr_methods.iter().copied());
        // rigor-rs#1278 review round 1: once an extender builds, every alias
        // its extended module (or what it includes) declares is resolved in
        // the extender's definition, so the alias name is present even when
        // the module alone could not resolve the original.
        own.extend(entry.aliases.keys().copied());
        // Alias originals resolve against own members, earlier imports, or
        // the module's self-types. The reference's Sorter orders alias chains;
        // this fixpoint reaches the same closure (a pure cycle stays absent
        // and fails the reference's build).
        loop {
            let mut grew = false;
            for (&new_name, &old_name) in &entry.aliases {
                if own.contains(new_name) {
                    continue;
                }
                if own.contains(old_name)
                    || imported.contains(old_name)
                    || self_type.contains(old_name)
                {
                    own.insert(new_name);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        imported.extend(own);
        // Prepended modules are imported after the module's own members.
        for (w, ctx) in &entry.prepends_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                match self.interface_method_names.get(leaf) {
                    Some(names) => imported.extend(names.iter().copied()),
                    None => uncertain = true,
                }
                continue;
            }
            if let Some(k) = self.resolve_written_ref(w, ctx) {
                if self.qualified.get(k).is_some_and(|e| e.is_module) {
                    match self.qualified_define_instance_surface(k, memo) {
                        Some(surface) => imported.extend(surface.iter().copied()),
                        None => uncertain = true,
                    }
                }
            }
        }
        memo.stack.remove(&stack_key);
        let out = (!uncertain).then(|| Arc::new(imported));
        memo.define_instance.insert(key, out.clone());
        out
    }

    /// The qualified twin of the self-type clause resolution in
    /// [`Self::qualified_extended_module_surface_has`]: the set of methods a
    /// module's self-types supply (the reference's `self_type_methods` hash).
    /// A module with no written self-type has the implicit `Object` self-type;
    /// an interface self-type contributes its declared method names; a
    /// class/module self-type contributes that type's own instance definition
    /// (which folds its own self-types too). An unresolvable self-type yields
    /// `None` (decline).
    fn qualified_module_self_type_surface(
        &self,
        qname: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (true, qname);
        if let Some(cached) = memo.self_type.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::SelfType, true, qname);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.qualified.get(qname) else {
            memo.stack.remove(&stack_key);
            memo.self_type.insert(key, None);
            return None;
        };
        if !entry.is_module {
            memo.stack.remove(&stack_key);
            let out = Some(Arc::default());
            memo.self_type.insert(key, out.clone());
            return out;
        }
        let out = if entry.self_types_written.is_empty() {
            self.qualified_build_instance_surface("Object", memo)
        } else {
            let mut surface: HashSet<&'static str> = HashSet::new();
            let mut ok = true;
            for (w, ctx) in &entry.self_types_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                if leaf.starts_with('_') {
                    match self.interface_method_names.get(leaf) {
                        Some(names) => surface.extend(names.iter().copied()),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                    continue;
                }
                match self.resolve_written_ref(w, ctx) {
                    Some(k) => match self.qualified_build_instance_surface(k, memo) {
                        Some(s) => surface.extend(s.iter().copied()),
                        None => {
                            ok = false;
                            break;
                        }
                    },
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            ok.then(|| Arc::new(surface))
        };
        memo.stack.remove(&stack_key);
        memo.self_type.insert(key, out.clone());
        out
    }

    /// The full instance-definition surface of `qname` — the reference's
    /// `build_instance` / `define_interface` target a self-type clause names.
    /// A module's own definition also folds its self-types. `None` marks an
    /// unknown/unresolvable surface (conservative decline).
    fn qualified_build_instance_surface(
        &self,
        qname: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (true, qname);
        if let Some(cached) = memo.build_instance.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::BuildInstance, true, qname);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.qualified.get(qname) else {
            memo.stack.remove(&stack_key);
            memo.build_instance.insert(key, None);
            return None;
        };
        let (chain, complete) = self.qualified_ancestors(qname);
        if !complete {
            memo.stack.remove(&stack_key);
            memo.build_instance.insert(key, None);
            return None;
        }
        let mut surface: HashSet<&'static str> = HashSet::new();
        for anc in &chain {
            if let Some(e) = self.qualified.get(anc) {
                surface.extend(e.methods.keys().copied());
                surface.extend(e.attr_methods.iter().copied());
            }
        }
        // Each ancestor's own `define_instance` contribution, which resolves
        // that entry's aliases through its own includes/prepends and (for a
        // module) its self-type (rigor-rs#1293). Without this an alias whose
        // original lives on a module's self-type never reaches the surface of
        // an includer.
        for anc in &chain {
            match self.qualified_define_instance_surface(anc, memo) {
                Some(s) => surface.extend(s.iter().copied()),
                None => {
                    memo.stack.remove(&stack_key);
                    memo.build_instance.insert(key, None);
                    return None;
                }
            }
        }
        loop {
            let mut grew = false;
            for anc in &chain {
                if let Some(e) = self.qualified.get(anc) {
                    for (&new_name, &old_name) in &e.aliases {
                        if !surface.contains(new_name) && surface.contains(old_name) {
                            surface.insert(new_name);
                            grew = true;
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        if entry.is_module {
            match self.qualified_module_self_type_surface(qname, memo) {
                Some(s) => surface.extend(s.iter().copied()),
                None => {
                    memo.stack.remove(&stack_key);
                    memo.build_instance.insert(key, None);
                    return None;
                }
            }
        }
        memo.stack.remove(&stack_key);
        let out = Some(Arc::new(surface));
        memo.build_instance.insert(key, out.clone());
        out
    }

    /// The short-key twin of [`Self::qualified_extended_module_surface_has`].
    /// Short-key entries keep leaf mixin names and have no written contexts;
    /// their self-types are resolved through the qualified registry.
    fn short_extended_module_surface_has(
        &self,
        module_name: &'static str,
        method: &str,
    ) -> bool {
        let mut memo = self.extended_surface_memo.lock().unwrap();
        match self.short_define_instance_surface(module_name, &mut memo) {
            Some(surface) => surface.contains(method),
            None => true,
        }
    }

    fn short_define_instance_surface(
        &self,
        name: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (false, name);
        if let Some(cached) = memo.define_instance.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::DefineInstance, false, name);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.classes.get(name) else {
            memo.stack.remove(&stack_key);
            let out = Some(Arc::default());
            memo.define_instance.insert(key, out.clone());
            return out;
        };
        let mut imported: HashSet<&'static str> = HashSet::new();
        let mut uncertain = false;
        for &inc in &entry.includes {
            let leaf = inc.rsplit("::").next().unwrap_or(inc);
            if leaf.starts_with('_') {
                match self.interface_method_names.get(leaf) {
                    Some(names) => imported.extend(names.iter().copied()),
                    None => uncertain = true,
                }
                continue;
            }
            if self.classes.get(inc).is_some_and(|e| e.is_module) {
                match self.short_define_instance_surface(inc, memo) {
                    Some(surface) => imported.extend(surface.iter().copied()),
                    None => uncertain = true,
                }
            }
        }
        let self_type = match self.short_module_self_type_surface(name, memo) {
            Some(surface) => surface,
            None => {
                uncertain = true;
                Arc::default()
            }
        };
        let mut own: HashSet<&'static str> = HashSet::new();
        own.extend(entry.methods.keys().copied());
        own.extend(entry.attr_methods.iter().copied());
        // rigor-rs#1278 review round 1: the alias name is present on any
        // extender whose build resolved it (and is harmless when the
        // extender itself failed and declines).
        own.extend(entry.aliases.keys().copied());
        loop {
            let mut grew = false;
            for (&new_name, &old_name) in &entry.aliases {
                if own.contains(new_name) {
                    continue;
                }
                if own.contains(old_name)
                    || imported.contains(old_name)
                    || self_type.contains(old_name)
                {
                    own.insert(new_name);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        imported.extend(own);
        for &pre in &entry.prepends {
            let leaf = pre.rsplit("::").next().unwrap_or(pre);
            if leaf.starts_with('_') {
                match self.interface_method_names.get(leaf) {
                    Some(names) => imported.extend(names.iter().copied()),
                    None => uncertain = true,
                }
                continue;
            }
            if self.classes.get(pre).is_some_and(|e| e.is_module) {
                match self.short_define_instance_surface(pre, memo) {
                    Some(surface) => imported.extend(surface.iter().copied()),
                    None => uncertain = true,
                }
            }
        }
        memo.stack.remove(&stack_key);
        let out = (!uncertain).then(|| Arc::new(imported));
        memo.define_instance.insert(key, out.clone());
        out
    }

    fn short_module_self_type_surface(
        &self,
        name: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (false, name);
        if let Some(cached) = memo.self_type.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::SelfType, false, name);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.classes.get(name) else {
            memo.stack.remove(&stack_key);
            memo.self_type.insert(key, None);
            return None;
        };
        if !entry.is_module {
            memo.stack.remove(&stack_key);
            let out = Some(Arc::default());
            memo.self_type.insert(key, out.clone());
            return out;
        }
        let out = if entry.self_types_written.is_empty() {
            self.short_build_instance_surface("Object", memo)
        } else {
            let mut surface: HashSet<&'static str> = HashSet::new();
            let mut ok = true;
            for (w, ctx) in &entry.self_types_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                if leaf.starts_with('_') {
                    match self.interface_method_names.get(leaf) {
                        Some(names) => surface.extend(names.iter().copied()),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                    continue;
                }
                match self.resolve_written_ref(w, ctx) {
                    Some(k) => match self.qualified_build_instance_surface(k, memo) {
                        Some(s) => surface.extend(s.iter().copied()),
                        None => {
                            ok = false;
                            break;
                        }
                    },
                    None => {
                        if self.classes.contains_key(leaf) {
                            match self.short_build_instance_surface(leaf, memo) {
                                Some(s) => surface.extend(s.iter().copied()),
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        } else {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            ok.then(|| Arc::new(surface))
        };
        memo.stack.remove(&stack_key);
        memo.self_type.insert(key, out.clone());
        out
    }

    fn short_build_instance_surface(
        &self,
        name: &'static str,
        memo: &mut ExtendedSurfaceMemo,
    ) -> Surface {
        let key = (false, name);
        if let Some(cached) = memo.build_instance.get(&key) {
            return cached.clone();
        }
        let stack_key = (SurfaceKind::BuildInstance, false, name);
        if !memo.stack.insert(stack_key) {
            return None;
        }
        let Some(entry) = self.classes.get(name) else {
            memo.stack.remove(&stack_key);
            memo.build_instance.insert(key, None);
            return None;
        };
        let (chain, complete) = self.ancestors(name);
        if !complete {
            memo.stack.remove(&stack_key);
            memo.build_instance.insert(key, None);
            return None;
        }
        let mut surface: HashSet<&'static str> = HashSet::new();
        for anc in &chain {
            if let Some(e) = self.classes.get(anc) {
                surface.extend(e.methods.keys().copied());
                surface.extend(e.attr_methods.iter().copied());
            }
        }
        // The short-key twin of the qualified ancestor `define_instance`
        // contribution (rigor-rs#1293).
        for anc in &chain {
            match self.short_define_instance_surface(anc, memo) {
                Some(s) => surface.extend(s.iter().copied()),
                None => {
                    memo.stack.remove(&stack_key);
                    memo.build_instance.insert(key, None);
                    return None;
                }
            }
        }
        loop {
            let mut grew = false;
            for anc in &chain {
                if let Some(e) = self.classes.get(anc) {
                    for (&new_name, &old_name) in &e.aliases {
                        if !surface.contains(new_name) && surface.contains(old_name) {
                            surface.insert(new_name);
                            grew = true;
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        if entry.is_module {
            match self.short_module_self_type_surface(name, memo) {
                Some(s) => surface.extend(s.iter().copied()),
                None => {
                    memo.stack.remove(&stack_key);
                    memo.build_instance.insert(key, None);
                    return None;
                }
            }
        }
        memo.stack.remove(&stack_key);
        let out = Some(Arc::new(surface));
        memo.build_instance.insert(key, out.clone());
        out
    }

    /// Whether the `extend` member `(written, ctx)` resolves to a MODULE
    /// whose INSTANCE surface contains `method` — resolved as written
    /// through [`Self::resolve_written_ref`] (rigor-rs#908 review: a flat
    /// `class Foo::Bar; extend Util` resolves `Util` at ROOT only — a
    /// `Foo::Util` module must NOT answer it — while a nested decl's `extend
    /// Util` resolves `Nested::Util` lexically). An extend landing on a
    /// CLASS is `RBS::MixinClassError`: the whole definition fails and the
    /// module folds NOTHING, so `false` here (the caller's completeness
    /// side marks the surface unknown). `false` when nothing resolves — a
    /// surface the completeness side then marks unknown.
    fn extend_surface_has_instance(&self, written: &str, ctx: &[&'static str], method: &str) -> bool {
        let Some(q) = self.resolve_written_ref(written, ctx) else {
            return false;
        };
        let Some(m) = self.qualified.get(q) else {
            return false;
        };
        if !m.is_module {
            return false;
        }
        let (mod_chain, _) = self.qualified_ancestors(q);
        self.qualified_lookup_on_chain(&mod_chain, method, 0).is_some()
            || self.qualified_attr_on_chain(&mod_chain, method)
            || self.qualified_extended_module_surface_has(q, method)
    }

    /// Whether the `extend` member `(written, ctx)` resolves to a MODULE
    /// whose INSTANCE surface is fully known — the same resolution as
    /// [`Self::extend_surface_has_instance`] but for completeness: an
    /// unresolvable extend, a class extend target (`RBS::MixinClassError`
    /// — the whole definition fails), or a module whose ancestor walk is
    /// itself truncated marks the singleton surface unknown. Mirrors
    /// `singleton_lookup`'s "a referenced `extend`ed module that isn't
    /// loaded truncates the surface" rule.
    fn extend_surface_complete(&self, written: &str, ctx: &[&'static str]) -> bool {
        let Some(q) = self.resolve_written_ref(written, ctx) else {
            return false;
        };
        self.qualified_define_instance_complete(q)
    }

    /// Whether the `define_instance` surface of module `q` is fully known:
    /// its ancestor walk completes, or — rigor-rs#1320 — it is a module whose
    /// own instance build failed on an unresolved member type (soft
    /// `def_nil`) while its `define_instance` contribution still builds.
    fn qualified_define_instance_complete(&self, q: &'static str) -> bool {
        let Some(m) = self.qualified.get(q) else {
            return false;
        };
        if !m.is_module {
            return false;
        }
        if self.qualified_ancestors(q).1 {
            return true;
        }
        if m.instance_alias_only {
            return self.qualified_declaration_chain_complete(q);
        }
        if m.instance_unbuildable && m.instance_def_nil {
            let mut memo = self.extended_surface_memo.lock().unwrap();
            return self.qualified_define_instance_surface(q, &mut memo).is_some();
        }
        false
    }

    /// Walk the full flattened ancestor chain; a method is present if ANY
    /// ancestor defines it directly OR via an instance `alias`. Conservative
    /// gate: if the chain is not fully loaded (an ancestor missing from the
    /// set), return `true` ("assume present") so absence is never falsely
    /// witnessed. Absence (`false`) is only returned when every ancestor is
    /// loaded and none defines (or aliases) the method.
    pub fn class_has_method(&self, class_name: &str, method: &str) -> bool {
        if !self.classes.contains_key(class_name) {
            return false;
        }
        // rigor-rs#1308: when the isolated qualified registry holds this exact
        // name, answer over that entry and its written ancestor chain. The
        // short registry merges every same-leaf declaration, so a namespaced
        // `App::String` / `App::Comparable` / `App::Range` can truncate the
        // core class's short chain (making every absent method answer
        // "present") and a namespaced `App::Integer` can add a method the core
        // class never had. The reference keeps the two classes apart. The
        // short path remains only for a short key with no qualified twin.
        if self.qualified.contains_key(class_name) {
            return self.qualified_class_has_method(class_name, method);
        }
        let (chain, complete) = self.ancestors(class_name);
        if self.lookup_on_chain(&chain, method).is_some() {
            return true;
        }
        // S1: an RBS ATTRIBUTE member (`attr_reader host: String?`) defines a
        // real method the `methods` table does not carry. See
        // `ClassEntry::attr_methods`.
        if self.attr_on_chain(&chain, method) {
            return true;
        }
        // rigor-rs#1293: an alias declared in a module whose original lives on
        // that module's self-type (`module A : K; alias ya y; end`) is imported
        // into an includer's instance surface by RBS's `define_instance`, but
        // the chain lookup above only resolves alias originals over the
        // ancestor chain. Consult the memoised build-instance surface as an
        // additional PRESENT source (the self-type methods themselves are not
        // imported, only the alias names).
        {
            let mut memo = self.extended_surface_memo.lock().unwrap();
            if let Some((&key, _)) = self.classes.get_key_value(class_name) {
                if let Some(surface) = self.short_build_instance_surface(key, &mut memo) {
                    if surface.contains(method) {
                        return true;
                    }
                }
            }
        }
        // Not found across the chain. Only witness absence if the chain is
        // fully loaded; otherwise assume present (zero false positive).
        !complete
    }

    /// Whether any class on a SHORT-key ancestor `chain` declares `method` as
    /// an RBS attribute member.
    fn attr_on_chain(&self, chain: &[&'static str], method: &str) -> bool {
        chain
            .iter()
            .any(|a| self.classes.get(a).is_some_and(|e| e.attr_methods.contains(method)))
    }

    /// The QUALIFIED-registry twin of [`Self::attr_on_chain`].
    fn qualified_attr_on_chain(&self, chain: &[&'static str], method: &str) -> bool {
        chain
            .iter()
            .any(|a| self.qualified.get(a).is_some_and(|e| e.attr_methods.contains(method)))
    }

    /// ADR-0042 Slice 3: the qualified-registry analogue of
    /// [`Self::class_has_method`] — instance-method existence over the ISOLATED
    /// qualified entry (`qualified["Status"]` = the project's own surface, NOT
    /// the short-key merge of project `Status` + stdlib `Process::Status`). The
    /// LEAF's own methods + instance aliases come from the qualified entry; its
    /// ANCESTORS resolve AS WRITTEN against their recorded lexical context
    /// through [`Self::qualified_ancestors`] / [`Self::resolve_written_ref`]
    /// (`collect_qualified`), so `Object`/`Kernel`/`BasicObject` are found and
    /// a namespaced same-leaf twin never leaks in. Absence is witnessed ONLY
    /// when the whole chain is loaded (conservative-complete, never a false
    /// positive).
    ///
    /// rigor-rs#1319: there is deliberately NO short-key ancestor fallback.
    /// The short `classes` map merges every same-leaf declaration, so a
    /// namespaced `App::Comparable` / `App::Object` / `App::Kernel` /
    /// `App::BasicObject` / `App::Enumerable` that DEFINES a method (or
    /// includes a loaded module defining one) leaks it into core receivers
    /// through the short chain even though the qualified chain resolves the
    /// core class's own written ancestors. The qualified walk is the faithful
    /// surface: every declaration populates the written fields, and a link it
    /// cannot resolve already reads as present (`!qcomplete`).
    pub fn qualified_class_has_method(&self, qname: &str, method: &str) -> bool {
        let Some((&qkey, entry)) = self.qualified.get_key_value(qname) else {
            return true; // unknown ⇒ silent
        };
        // The reference cannot build this INSTANCE definition ⇒ no known surface
        // ⇒ silent (`UNBUILDABLE_DEFINITIONS`). Checked before the leaf lookup
        // because the tables were emptied, which would otherwise read as
        // proven-absent.
        if entry.instance_unbuildable {
            return true;
        }
        // Leaf's own instance methods + instance aliases.
        if entry.methods.contains_key(method) || Self::instance_alias_resolves(entry, method) {
            return true;
        }
        // S1 (2026-08-08): the as-written ancestor walk. The PR #64 machinery
        // resolves every superclass/include/self-type reference AS WRITTEN
        // against its recorded lexical context (`collect_qualified` →
        // `resolve_written_ref`). Measured "proven absent" while the reference
        // is SILENT before this existed: `Digest::SHA256#hexdigest` /
        // `#digest` (`Digest::Base → Digest::Class → include Digest::Instance`,
        // whose leaves `Base`/`Class` are both ambiguous), probes v1/v2/v3/p7b.
        // A walk that could not resolve every link (`complete == false`) reads
        // as PRESENT — the safe direction for an absence witness, and exactly
        // the spec's "residual ambiguity ⇒ treat the method as present" rule.
        let (qchain, qcomplete) = self.qualified_ancestors(qname);
        if !qcomplete
            || self.qualified_lookup_on_chain(&qchain, method, 0).is_some()
            || self.qualified_attr_on_chain(&qchain, method)
        {
            return true;
        }
        // A module's SELF-TYPE constraint is part of ITS OWN instance surface in
        // RBS: `module PPMethods : _PPMethodsRequired` resolves `#text` /
        // `#breakable` / `#group` from the interface, and the reference's
        // definition for `PP::PPMethods` carries exactly those 3 alongside its
        // own 11. Consulted here as an additional PRESENT source only — never a
        // new absence witness, and never propagated to an includer (the
        // reference does not give a class that `include`s a self-typed module
        // the self type's methods).
        if self.qualified_self_type_provides(qname, method) {
            return true;
        }
        // rigor-rs#1293: the qualified twin of the build-instance surface
        // consult in `class_has_method` — a module's `define_instance`
        // contribution resolves its aliases through its self-type, and that
        // alias name is imported into an includer/prepender even though the
        // self-type's methods themselves are not.
        {
            let mut memo = self.extended_surface_memo.lock().unwrap();
            match self.qualified_build_instance_surface(qkey, &mut memo) {
                Some(surface) if surface.contains(method) => return true,
                None => return true,
                _ => {}
            }
        }
        // Absent across the leaf + its resolvable ancestry. The qualified
        // chain's completeness is the reference's build condition and was
        // checked above (`!qcomplete` returns present); the short-key merge is
        // never consulted (rigor-rs#1308, rigor-rs#1319).
        false
    }

    /// Whether `qname`'s own SELF-TYPE constraints supply `method`. An
    /// INTERFACE self type (`: _PPMethodsRequired`) contributes the interface's
    /// declared method names; a CLASS/MODULE self type (`: BasicObject`)
    /// contributes that entry's flattened qualified surface. A self type that
    /// resolves to nothing answers `true` — the surface is then not fully
    /// known, and an absence witness on it would be a false positive.
    ///
    /// Deliberately NON-recursive (a self type's own self type is not
    /// consulted): the walk cannot cycle, and the 2026-09-09 1202-class diff is
    /// the check that nothing is left uncovered.
    fn qualified_self_type_provides(&self, qname: &str, method: &str) -> bool {
        let Some(entry) = self.qualified.get(qname) else {
            return false;
        };
        for (w, ctx) in &entry.self_types_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                // The interface table is keyed by the LEAF name (see
                // `Builder::ingest_interface`).
                match self.interface_method_names.get(leaf) {
                    Some(names) => {
                        if names.contains(&method) {
                            return true;
                        }
                    }
                    None => return true,
                }
                continue;
            }
            match self.resolve_written_ref(w, ctx) {
                Some(k) => {
                    let (chain, complete) = self.qualified_ancestors(k);
                    if !complete
                        || self.qualified_lookup_on_chain(&chain, method, 0).is_some()
                        || self.qualified_attr_on_chain(&chain, method)
                    {
                        return true;
                    }
                }
                None => return true,
            }
        }
        false
    }

    /// Whether an INSTANCE `alias` on `entry` resolves `method` to a real
    /// instance method (`alias size length`). Walks the alias chain iteratively
    /// (bounded) — a free helper (no `self`): resolution stays within one
    /// `entry`'s own alias table. Mirrors the singleton alias resolution.
    fn instance_alias_resolves(entry: &ClassEntry, method: &str) -> bool {
        let mut cur = method;
        for _ in 0..16 {
            match entry.aliases.get(cur) {
                Some(&target) => {
                    if entry.methods.contains_key(target) {
                        return true;
                    }
                    cur = target;
                }
                None => return false,
            }
        }
        false
    }

    /// Whether `name` was declared as a `module` in RBS (the analogue of the
    /// reference `Environment#rbs_module?`). `false` for a class or an unknown
    /// name. Read only by `call.raise-non-exception`'s instance path.
    ///
    /// SHORT-key map: a nested declaration is filed under its LEAF name, so this
    /// answers `false` for `"Digest::Instance"` and `true` for the bare
    /// `"Instance"` (merged, defect-2 style, with every other nested `Instance`).
    /// Callers holding a qualified name want [`Self::is_qualified_module`].
    pub fn is_module(&self, name: &str) -> bool {
        self.classes.get(name).is_some_and(|e| e.is_module)
    }

    /// Whether `qname` — a name spelled as the QUALIFIED registry files it
    /// (`"Digest::Instance"`, `"Enumerable"`) — was declared as an RBS `module`.
    ///
    /// This is the faithful shape of the reference's `Environment#rbs_module?`,
    /// which parses the name and looks `env.class_decls[rbs_name]` up EXACTLY:
    /// no short-key collapse, so a project `class Instance` cannot make
    /// `Digest::Instance`'s moduleness leak onto it (or the reverse). A top-level
    /// module's qualified key IS its bare name, so `Kernel` / `Enumerable` /
    /// `Comparable` answer `true` here too. `false` for a class and for an
    /// unknown name (fail-soft, exactly as the reference's `rescue`).
    pub fn is_qualified_module(&self, qname: &str) -> bool {
        let qname = qname.strip_prefix("::").unwrap_or(qname);
        self.qualified.get(qname).is_some_and(|e| e.is_module)
    }

    /// Upstream v0.5.1 (#3769, `RbsLoader#core_or_stdlib_class?`): whether
    /// `qname` is declared by Ruby core or a stdlib library (the vendored
    /// `core/` + `stdlib/` files, never the overlay or a project `sig/`).
    pub fn core_or_stdlib_class(&self, qname: &str) -> bool {
        let qname = qname.strip_prefix("::").unwrap_or(qname);
        self.core_stdlib_classes.contains(qname)
    }

    /// The subtyping relation of two RBS-known class names, a faithful port of
    /// the reference `Environment::RbsHierarchy#class_ordering`
    /// (`environment/rbs_hierarchy.rb`): `Equal` when the (namespace-stripped)
    /// names match; `Unknown` when either class is unloaded; else `Subclass` when
    /// `lhs`'s ancestry includes `rhs`, `Superclass` when `rhs`'s ancestry
    /// includes `lhs`, else `Disjoint`.
    ///
    /// One conservative deviation from the reference (whose RBS `ancestors`
    /// always yields the COMPLETE linearization): rigor-rs's ancestor walk can be
    /// incomplete when some referenced ancestor is not loaded. When the two
    /// classes are UNRELATED (neither contains the other) but a chain is
    /// incomplete, this returns `Unknown` rather than `Disjoint`, so the caller
    /// never proves disjointness from a partial chain. A positive
    /// `Subclass`/`Superclass` witness stands regardless of completeness (finding
    /// the target IS the proof). For the raise rule's Exception/String targets the
    /// vendored chains are complete, so this matches the reference exactly.
    pub fn class_ordering(&self, lhs: &str, rhs: &str) -> ClassOrdering {
        let lhs = lhs.strip_prefix("::").unwrap_or(lhs);
        let rhs = rhs.strip_prefix("::").unwrap_or(rhs);
        if lhs == rhs {
            return ClassOrdering::Equal;
        }
        // A name is orderable only as the class it LITERALLY names. `classes`
        // additionally keys every NESTED decl by its leaf (`File::Stat`
        // registers `"Stat"`), so `contains` orders a bare `Stat` as
        // `File::Stat` where the reference's unresolved nominal `Stat` is
        // unorderable (rigor-rs#672: `x = [1]; case x when ::Stat; …; x.foo`
        // fired `for [1]` through a false `Disjoint`). `toplevel_classes`
        // holds exactly the genuine top-level declarations; a `::`-qualified
        // name is never in it, which preserves the old `classes` miss.
        if !self.toplevel_classes.contains(lhs) || !self.toplevel_classes.contains(rhs) {
            return ClassOrdering::Unknown;
        }
        let (lhs_anc, lhs_complete) = self.ancestors(lhs);
        let (rhs_anc, rhs_complete) = self.ancestors(rhs);
        if lhs_anc.contains(&rhs) {
            return ClassOrdering::Subclass;
        }
        if rhs_anc.contains(&lhs) {
            return ClassOrdering::Superclass;
        }
        if lhs_complete && rhs_complete {
            ClassOrdering::Disjoint
        } else {
            ClassOrdering::Unknown
        }
    }

    /// Enumerate every PUBLIC INSTANCE method name callable on `class_name` — its
    /// own methods plus those inherited over the flattened ancestor chain
    /// (superclass and included modules), plus instance `alias` names. Sorted and
    /// deduped. Empty when the class is unknown. Used by LSP completion (§12);
    /// unlike the diagnostic predicates this is advisory, so it enumerates the
    /// full known surface without a completeness gate.
    ///
    /// Private methods are EXCLUDED (LSP v4, matching the reference
    /// `CompletionProvider#method_completions`' `next nil unless method.public?`):
    /// a completion popup answers "what may I write after this receiver", and
    /// `"x".respond_to_missing?` is a NoMethodError. Visibility is judged
    /// per-declaring-ancestor, so a subclass that redefines an inherited private
    /// method publicly still offers it.
    pub fn instance_method_names(&self, class_name: &str) -> Vec<&'static str> {
        if !self.classes.contains_key(class_name) {
            return Vec::new();
        }
        let (chain, _complete) = self.ancestors(class_name);
        let mut set: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                set.extend(
                    entry.methods.keys().copied().filter(|m| !entry.private_methods.contains(m)),
                );
                // An `alias` member carries no visibility of its own in the RBS
                // AST, so it stays public — the conservative direction for an
                // advisory list (offering one extra name, never hiding a real one).
                set.extend(entry.aliases.keys().copied());
                // S1: attribute-generated methods are real completions too.
                set.extend(entry.attr_methods.iter().copied());
            }
        }
        set.into_iter().collect()
    }

    /// Enumerate every SINGLETON (class-object) method name callable on the class
    /// object `class_name`: the `def self.x` methods up its superclass chain, the
    /// instance methods of every `extend`ed module, singleton aliases, and the
    /// instance methods of the base classes the class object is itself an instance
    /// of (`Class`/`Module`/`Object`/`Kernel`/`BasicObject`). Sorted + deduped.
    /// Mirrors the surface of [`Self::class_has_singleton_method`]; advisory
    /// (no completeness gate), for LSP completion on a `Singleton` receiver.
    pub fn singleton_method_names(&self, class_name: &str) -> Vec<&'static str> {
        if !self.classes.contains_key(class_name) {
            return Vec::new();
        }
        let mut set: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();

        // The singleton superclass chain (the singleton class inherits down
        // `superclass`); on each, own `def self.x` + singleton aliases + the
        // instance methods of every `extend`ed module.
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else { break };
            if !seen.insert(key) {
                break; // cycle guard.
            }
            set.extend(entry.singleton_methods.keys().copied());
            set.extend(entry.singleton_aliases.keys().copied());
            for &module in &entry.extends {
                for m in self.instance_method_names(module) {
                    set.insert(m);
                }
            }
            cur = entry.superclass;
        }

        // The class object is itself an instance of `Class` (→ `Module` →
        // `Object` → `Kernel`/`BasicObject`), so those instance methods respond
        // on it (`.new`, `.name`, `.tap`, …).
        for base in ["Class", "Module", "Object", "Kernel", "BasicObject"] {
            for m in self.instance_method_names(base) {
                set.insert(m);
            }
        }
        set.into_iter().collect()
    }

    /// LSP v4 `Foo::|` completion: the immediate child namespaces of `parent_fqn`
    /// in the qualified registry, as `(leaf name, is_module)` pairs, sorted and
    /// deduped. `"Process"` yields `[("Status", false), ("UID", true), …]`.
    ///
    /// Immediate children only — a leaf still containing `::` is a grandchild and
    /// is not writable at this cursor. Mirrors the reference's
    /// `enumerate_constant_children`, which walks `RbsLoader#known_class_names_set`
    /// for `parent::<one segment>`; the qualified registry (ADR-0042) is this
    /// port's equivalent surface, so like the reference this sees RBS-declared and
    /// project-`sig/` namespaces, NOT constants defined in the edited buffer.
    pub fn namespace_children(&self, parent_fqn: &str) -> Vec<(&'static str, bool)> {
        let prefix = format!("{parent_fqn}::");
        let mut set: std::collections::BTreeMap<&'static str, bool> =
            std::collections::BTreeMap::new();
        for (&qual, entry) in &self.qualified {
            let Some(leaf) = qual.strip_prefix(prefix.as_str()) else {
                continue;
            };
            if leaf.is_empty() || leaf.contains("::") {
                continue;
            }
            set.insert(leaf, entry.is_module);
        }
        set.into_iter().collect()
    }

    /// Whether the class OBJECT `class_name` responds to a singleton (class)
    /// method `method`. Conservative (zero false positive): returns `true`
    /// ("present ⇒ stay silent") unless the full singleton surface is known to
    /// lack it.
    ///
    /// The singleton surface is the union of:
    ///   (a) `class_name`'s own `def self.x` methods PLUS those of every
    ///       superclass up its chain (the singleton class inherits down the
    ///       superclass chain), AND the INSTANCE methods of every module each of
    ///       those classes `extend`s (`extend M` folds `M`'s instance methods
    ///       into the class object — e.g. `SecureRandom extend Random::Formatter`
    ///       makes `SecureRandom.hex` a class method); AND
    ///   (b) the INSTANCE methods of `Class`/`Module`/`Object`/`Kernel`/
    ///       `BasicObject` — the class object is itself an instance of `Class`,
    ///       so e.g. `Time.name`, `Time.new`, `Time.tap`, `Time.instance_methods`
    ///       are all present and must NOT be witnessed absent.
    ///
    /// Absence (`false`) is returned ONLY when the whole surface is known: the
    /// class is loaded, its superclass chain is COMPLETE, all five base classes
    /// are loaded, and none of (a)/(b) defines `method`. If the class is unknown,
    /// its chain is incomplete, or any base class is missing ⇒ `true`.
    pub fn class_has_singleton_method(&self, class_name: &str, method: &str) -> bool {
        // rigor-rs#1347: a failed singleton definition (its own, or the
        // Class/Module base instance definition it builds on) has no known
        // surface, so absence is inconclusive.
        if self.singleton_receiver_failed(class_name) {
            return true;
        }
        // A project-introduced class/module whose INSTANCE definition cannot
        // build (a class mixed in, a module superclass, an undeclared module
        // self-type on the chain …) reads `Dynamic[top]` on the reference for
        // singleton calls too (`C.zzz` stays silent beside the
        // `rbs.coverage.definition-build-failed` row), so absence is
        // inconclusive here. The reconstructed failure facts also cover the
        // singleton-only links (`extend M` with an undeclared self-type).
        if self.qualified_project_sig_classes.contains(class_name)
            && (!self.project_sig_chain_ok(class_name)
                || self.definition_build_facts.failures.contains_key(class_name)
                || self.definition_build_facts.unclassified.contains(class_name))
        {
            return true;
        }
        // ADR-0042 Slice 2: a QUALIFIED name (`ERB::Util`) is absent from the
        // short-key `classes` map but present in the qualified registry — route
        // it to the qualified singleton resolution. A top-level name (its own
        // qualified key == its short key) is handled by the short-key path
        // below unchanged (this branch only fires for a genuinely-namespaced
        // name the short map lacks), so no existing behavior moves.
        if !self.classes.contains_key(class_name) && self.qualified.contains_key(class_name) {
            return self.qualified_class_has_singleton_method(class_name, method);
        }
        // Unknown class ⇒ stay silent.
        if !self.classes.contains_key(class_name) {
            return true;
        }
        // (a) Own + inherited singleton methods, walking the superclass chain.
        let (found, complete) = self.singleton_lookup(class_name, method);
        if found {
            return true;
        }
        // (b) Instance methods of the class object's own ancestry (it is a
        //     `Class`) — `new`, `name`, etc. from Class/Module/Object/Kernel/
        //     BasicObject. Their presence is also a completeness precondition.
        let (bases_found, bases_loaded) =
            self.singleton_bases_lookup(method, self.receiver_is_module(class_name));
        if bases_found {
            return true;
        }
        // Not found anywhere. Witness absence ONLY when the whole surface is
        // known: the singleton superclass chain is complete AND all five base
        // classes are loaded. Otherwise stay silent.
        if complete && bases_loaded {
            return false;
        }
        true
    }

    /// Whether `method` is an instance method of the class object's own ancestry
    /// — the five base classes a class object is/inherits (Class, Module, Object,
    /// Kernel, BasicObject) — plus whether all five are loaded (a completeness
    /// precondition). Shared by [`Self::class_has_singleton_method`] and the
    /// singleton-alias resolution, so an alias whose TARGET is a base method
    /// (`alias self.compile self.new`, where `new` is `Class#new`) resolves.
    fn singleton_bases_lookup(&self, method: &str, receiver_is_module: bool) -> (bool, bool) {
        if self.singleton_base_failed(receiver_is_module) {
            return (false, false);
        }
        // A class object is an instance of `Class`; a module object of
        // `Module`. Each base's own instance ancestor chain already carries
        // the rest (`Class < Module < Object` and `Kernel`/`BasicObject`), so
        // a module object never reaches `Class#new` / `Class#superclass`.
        // Read the QUALIFIED registry: the short map merges a nested same-leaf
        // twin (`Foo::Class`) into the top-level entry, which must not truncate
        // the real base chain (#1363).
        let base = if receiver_is_module { "Module" } else { "Class" };
        if !self.qualified.contains_key(base) {
            return (false, false);
        }
        let (chain, complete) = self.qualified_ancestors(base);
        let found = self.lookup_on_qualified_chain(&chain, method).is_some();
        (found, complete)
    }

    /// `lookup_on_chain` over the QUALIFIED method table (top-level core names
    /// are in both maps; only the qualified walk is immune to same-leaf nested
    /// twins merged into the short map).
    fn lookup_on_qualified_chain(
        &self,
        chain: &[&'static str],
        method: &str,
    ) -> Option<(Option<&'static str>, ArityEnvelope, bool)> {
        let target = self.resolve_method_on_chain(MethodTable::Qualified, chain, method)?;
        self.resolved_slot(target)
    }

    /// Walk `class_name` and its superclass chain collecting OWN singleton
    /// methods AND the instance methods of every `extend`ed module on the way.
    /// Returns `(found, complete)`: `found` is whether `method` is on that
    /// surface; `complete` is `false` if a referenced superclass OR any
    /// `extend`ed module is not in the loaded set (surface truncated), mirroring
    /// the completeness notion of [`Self::ancestors`]. The incompleteness from a
    /// missing extended module is the critical no-false-positive guard: if e.g.
    /// `Random::Formatter` (extended by `SecureRandom`) is not loaded, the
    /// surface is unknown ⇒ caller stays silent.
    fn singleton_lookup(&self, class_name: &str, method: &str) -> (bool, bool) {
        // Gather the singleton superclass chain (the singleton class inherits
        // down `superclass`), tracking completeness: a referenced superclass or
        // `extend`ed module that isn't loaded truncates the surface.
        let mut chain: Vec<&'static str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut complete = true;
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else {
                complete = false; // referenced superclass not loaded.
                break;
            };
            if !seen.insert(key) {
                break; // Defensive: cycle guard.
            }
            // Same reason as `collect`, singleton side: an unbuildable singleton
            // definition contributes no KNOWN class-method surface, so the chain
            // must read as truncated.
            if entry.singleton_unbuildable {
                complete = false;
            }
            chain.push(key);
            for &module in &entry.extends {
                // `extend M` folds M's INSTANCE methods into this class object,
                // so an M whose instance definition does not build truncates the
                // singleton surface just as an unloaded M does. `singleton_ancestors`
                // recurses `instance_ancestors(M)`, so an unbuildable self-type
                // (cycle / missing target) truncates it too.
                if self
                    .classes
                    .get(module)
                    .is_none_or(|m| m.instance_unbuildable && !m.instance_def_nil)
                {
                    complete = false;
                }
                let q = if self.qualified.contains_key(module) {
                    Some(module)
                } else {
                    self.resolve_short_unambiguous(module)
                };
                if q.is_some_and(|q| !self.qualified_define_instance_complete(q)) {
                    complete = false;
                }
            }
            cur = entry.superclass;
        }
        let found = self.singleton_on_chain(&chain, method, 0);
        (found, complete)
    }

    /// Whether `method` is on the class object's surface across the singleton
    /// `chain`: a direct `def self.x` on any class, an INSTANCE method of any
    /// `extend`ed module, or a singleton ALIAS resolving (bounded) to one of
    /// those. Existence-only; completeness is computed by the caller.
    fn singleton_on_chain(&self, chain: &[&'static str], method: &str, depth: usize) -> bool {
        // (1) A direct singleton method on any class in the chain — including
        //     one generated by a SINGLETON attribute member (`attr_reader
        //     self.x`), S1.
        for &anc in chain {
            if let Some(entry) = self.classes.get(anc) {
                if entry.singleton_methods.contains_key(method)
                    || entry.singleton_attr_methods.contains(method)
                {
                    return true;
                }
            }
        }
        // (2) An `extend`ed module's INSTANCE method (extend folds M's instance
        //     methods into the class object's singleton surface).
        for &anc in chain {
            if let Some(entry) = self.classes.get(anc) {
                for &module in &entry.extends {
                    if self.classes.contains_key(module) {
                        let (mod_chain, _) = self.ancestors(module);
                        if self.lookup_on_chain(&mod_chain, method).is_some()
                            || self.attr_on_chain(&mod_chain, method)
                            || self.short_extended_module_surface_has(module, method)
                        {
                            return true;
                        }
                    }
                }
            }
        }
        // (3) A singleton alias `method -> old`, resolved over the same chain.
        //     Bounded to defend against a pathological alias cycle.
        if depth >= 16 {
            return false;
        }
        for &anc in chain {
            if let Some(entry) = self.classes.get(anc) {
                if let Some(&old) = entry.singleton_aliases.get(method) {
                    // The alias target may live on the singleton chain OR on the
                    // base-class surface (`alias self.compile self.new`, where
                    // `new` is `Class#new`), so check both.
                    let receiver_is_module = chain
                        .first()
                        .and_then(|k| self.classes.get(k))
                        .is_some_and(|e| e.is_module);
                    if self.singleton_on_chain(chain, old, depth + 1)
                        || self.singleton_bases_lookup(old, receiver_is_module).0
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Resolve a method's return class over the ancestor chain (first defining
    /// ancestor wins), resolving through `alias` definitions. `None` if the
    /// return is not a known concrete class (or the method is unknown).
    /// Whether every overload of `class_name#method` carries core RBS's
    /// `%a{implicitly-returns-nil}` annotation. A cheap probe for the call
    /// typing paths that answer through the flat return slot instead of
    /// [`Self::concrete_instance_return_for_call_with_receiver_args_and_binding`].
    pub fn method_implicitly_returns_nil(&self, class_name: &str, method: &str) -> bool {
        if self.instance_receiver_failed(class_name) {
            return false;
        }
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        let target = if let Some((&key, _)) = self.qualified.get_key_value(qkey) {
            self.resolve_method_on_key(MethodTable::Qualified, key, method)
        } else if let Some((&key, _)) = self.classes.get_key_value(class_name) {
            self.resolve_method_on_key(MethodTable::Short, key, method)
        } else {
            let (chain, _) = self.ancestors(class_name);
            self.resolve_method_on_chain(MethodTable::Short, &chain, method)
        };
        target
            .and_then(|t| self.resolved_overloads(t))
            .is_some_and(|overloads| {
                !overloads.is_empty() && overloads.iter().all(|ov| ov.implicitly_returns_nil)
            })
    }

    pub fn method_return(&self, class_name: &str, method: &str) -> Option<&'static str> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: route through the qualified registry whenever this
        // exact name has a qualified entry, mirroring `class_has_method`
        // (rigor-rs#1308/#1319). The short `classes` map merges every
        // same-leaf declaration, so a namespaced core twin (`App::Kernel`,
        // `App::Object`, `App::String`, `App::Comparable`) would otherwise
        // leak its return into core receivers. The short path remains only
        // for a short key with no qualified twin.
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_return_core(class_name, method).map(|(r, _)| r);
        }
        let ret = self
            .chain_method_lookup(class_name, method)
            .and_then(|(ret, _, _)| ret);
        self.resolve_call_site_return(ret, class_name)
    }

    /// `lookup_on_chain(ancestors(class_name), method)` through the
    /// per-(class, method) memo — the shared walk of [`Self::method_return`]
    /// and [`Self::method_return_nilable`] (rigor-rs#658: a receiver chain's
    /// `type_call` asked the same `("Array", "push")` query per level). A
    /// class the short map does not hold computes the plain walk (its chain
    /// declines at once) — the qualified branch sits ABOVE every caller and
    /// fires whenever `class_name` has a qualified entry (rigor-rs#1333), so
    /// this short walk serves only a short key with no qualified twin.
    fn chain_method_lookup(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<MethodSlot> {
        let Some((&key, _)) = self.classes.get_key_value(class_name) else {
            let (chain, _) = self.ancestors(class_name);
            let target = self.resolve_method_on_chain(MethodTable::Short, &chain, method)?;
            return self.resolved_slot(target);
        };
        if let Some(hit) = self
            .method_memo
            .lock()
            .unwrap()
            .get(&key)
            .and_then(|m| m.lookup.get(method))
        {
            return *hit;
        }
        let out = self
            .resolve_method_on_key(MethodTable::Short, key, method)
            .and_then(|t| self.resolved_slot(t));
        self.method_memo
            .lock()
            .unwrap()
            .entry(key)
            .or_default()
            .lookup
            .insert(method.into(), out);
        out
    }

    /// QUERIED with (the receiver), yielding that class's interned key so the
    /// result round-trips to a Nominal the rules can witness against. A receiver
    /// the index does not model resolves to `None` (⇒ Dynamic), never to the
    /// sentinel string itself. Every other return passes through untouched.
    fn resolve_call_site_return(
        &self,
        ret: Option<&'static str>,
        receiver: &str,
    ) -> Option<&'static str> {
        match ret {
            Some(r) if r == SELF_RETURN => self.classes.get_key_value(receiver).map(|(&k, _)| k),
            other => other,
        }
    }

    /// The structured TUPLE return of `class_name#method` — the descriptor
    /// [`Self::method_return`] cannot carry (a tuple collapses to `None` there).
    /// First-definer-wins over the flattened ancestor chain, resolving instance
    /// `alias`es in each declaring entry's context (rigor-rs#1302). `None` ⇒ no
    /// tuple return ⇒ every caller behaves exactly as before.
    pub fn method_tuple_return(&self, class_name: &str, method: &str) -> Option<&[RbsReturnShape]> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a tuple shape.
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_tuple_return(class_name, method);
        }
        let target = match self.classes.get_key_value(class_name) {
            Some((&key, _)) => self.resolve_method_on_key(MethodTable::Short, key, method),
            None => {
                let (chain, _) = self.ancestors(class_name);
                self.resolve_method_on_chain(MethodTable::Short, &chain, method)
            }
        }?;
        self.resolved_tuple(target)
    }

    /// The singleton twin of [`Self::method_tuple_return`]
    /// (`Process.wait2 -> [Integer, Process::Status]`), walked over the own
    /// superclass chain like [`Self::singleton_method_return`]. Singleton aliases
    /// are not chased (under-emit).
    pub fn singleton_method_tuple_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<&[RbsReturnShape]> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a singleton
        // tuple shape.
        if self.qualified.contains_key(class_name) {
            return self.qualified_singleton_tuple_return(class_name, method);
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let (&key, entry) = self.classes.get_key_value(name)?;
            if !seen.insert(key) {
                return None; // superclass cycle guard.
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return None;
            }
            if entry.singleton_methods.contains_key(method) {
                return entry.singleton_tuple_returns.get(method).map(|v| v.as_slice());
            }
            cur = entry.superclass;
        }
        None
    }

    /// Every class name reachable as an element of ANY tuple return in the loaded
    /// RBS (instance + singleton, nested tuples included), sorted + deduped.
    ///
    /// The id-registration seam: a tuple element can name a class that never
    /// appears as a constant in the analyzed source (`Process::Status` is reached
    /// only THROUGH `Process.wait2`), so the source-side registry has no identity
    /// to mint a `Nominal` against. Enumerating the closed set here lets the
    /// registry pre-register exactly those names — declaration-driven, with no
    /// name special-casing.
    pub fn tuple_return_class_names(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for entry in self.classes.values() {
            for shapes in entry.tuple_returns.values().chain(entry.singleton_tuple_returns.values())
            {
                for shape in shapes {
                    shape.collect_class_names(&mut out);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The RETURN class of the CLASS method `class_name.method` (M2-GO slice 4)
    /// — the singleton counterpart of [`Self::method_return`], diagnostic-grade:
    /// the stored return is already collapsed under the all-overloads-agree
    /// discipline (class, nil bit AND instance-ness must agree across every
    /// overload, else `None` — so `Regexp.last_match`, whose overloads return
    /// `MatchData?` vs `String?`, declines by construction). An `-> instance`
    /// return resolves LATE-BOUND to the QUERIED class (an inherited
    /// `Date.today -> instance` called as `DateTime.today` yields a DateTime).
    ///
    /// Deliberately narrower than `singleton_return_lookup` (the sig-gen
    /// surface, untouched): only own/inherited `def self.x` resolves; the
    /// `extend`ed-module and base-object (`Class`/`Module`) surfaces stay
    /// untyped — `name`/`to_s` are handled by the caller (C3a Part B) and
    /// anything else declines (FP-safe under-emit).
    pub fn singleton_method_return(&self, class_name: &str, method: &str) -> Option<&'static str> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a singleton
        // return.
        if self.qualified.contains_key(class_name) {
            return self.qualified_singleton_method_return(class_name, method, 0);
        }
        self.singleton_method_return_inner(class_name, method, 0)
    }

    /// Whether `class_name#method`'s author-declared RBS return is `void`
    /// (ADR-100, consumed by `static.value-use.void`). Resolved at the FIRST
    /// defining ancestor — the same first-definer-wins walk `method_return`
    /// rides, with instance aliases resolved in their declaring entry's own
    /// context (rigor-rs#1302) — so an override that redeclares a non-void
    /// return correctly reads non-void.
    pub fn method_return_is_void(&self, class_name: &str, method: &str) -> bool {
        if self.instance_receiver_failed(class_name) {
            return false;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a void mark.
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_return_is_void(class_name, method);
        }
        let target = match self.classes.get_key_value(class_name) {
            Some((&key, _)) => self.resolve_method_on_key(MethodTable::Short, key, method),
            None => {
                let (chain, _) = self.ancestors(class_name);
                self.resolve_method_on_chain(MethodTable::Short, &chain, method)
            }
        };
        target.is_some_and(|t| self.resolved_is_void(t))
    }

    /// The singleton twin of [`Self::method_return_is_void`]
    /// (`def self.x: () -> void`), walked over the own superclass chain like
    /// [`Self::singleton_method_return`].
    pub fn singleton_method_is_void(&self, class_name: &str, method: &str) -> bool {
        if self.singleton_receiver_failed(class_name) {
            return false;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a singleton
        // void mark.
        if self.qualified.contains_key(class_name) {
            return self.qualified_singleton_is_void(class_name, method);
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else {
                return false;
            };
            if !seen.insert(key) {
                return false;
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return false;
            }
            if entry.singleton_methods.contains_key(method) {
                return entry.void_singleton_methods.contains(method);
            }
            cur = entry.superclass;
        }
        false
    }

    fn singleton_method_return_inner(
        &self,
        class_name: &str,
        method: &str,
        depth: usize,
    ) -> Option<&'static str> {
        let (ret, nilable) =
            self.singleton_method_return_nilable_inner(class_name, method, depth)?;
        // A nilable return (`String?`) is not a non-nil nominal: the flat slot
        // would mint the bare class and fire diagnostics on a value that may be
        // nil. Decline here; the nil-aware accessor carries the bit.
        if nilable {
            return None;
        }
        Some(ret)
    }

    /// [`Self::singleton_method_return_inner`] with the definer's nil bit
    /// (`nilable_singleton_methods`) — `(return, nilable)`.
    fn singleton_method_return_nilable_inner(
        &self,
        class_name: &str,
        method: &str,
        depth: usize,
    ) -> Option<(&'static str, bool)> {
        // Alias-chain bound (`alias self.pwd self.getwd` → one hop; a
        // pathological alias cycle terminates here).
        if depth >= 16 {
            return None;
        }
        let (&self_key, _) = self.classes.get_key_value(class_name)?;
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else {
                return None; // unknown ancestor: the chain is not fully modeled.
            };
            if !seen.insert(key) {
                return None; // superclass cycle guard.
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return None;
            }
            if let Some(&(ret, _, is_instance)) = entry.singleton_methods.get(method) {
                let nilable = entry.nilable_singleton_methods.contains(method);
                return if is_instance { Some(self_key) } else { ret }.map(|r| (r, nilable));
            }
            // A singleton ALIAS (`alias self.pwd self.getwd`) resolves through
            // its target on the QUERIED class (instance-binding preserved).
            if let Some(&target) = entry.singleton_aliases.get(method) {
                return self.singleton_method_return_nilable_inner(class_name, target, depth + 1);
            }
            cur = entry.superclass;
        }
        None
    }

    /// Resolve `class_name#method` to `(return class, nilable)` over the
    /// ancestor chain — the nil-aware variant of [`Self::method_return`], used
    /// ONLY by `call.possible-nil-receiver`. `nilable` is `true` iff the RBS
    /// return is an `Optional` (`String?` ⇒ `(String, true)`); a plain return
    /// is `(C, false)`. `None` when the return is not a resolvable concrete
    /// class (so the nil-receiver pass never mints `T | nil` from a Dynamic /
    /// unknown return). Nilability rides the same alias resolution as the class
    /// (`String#size -> length` inherits `length`'s nilability).
    pub fn method_return_nilable(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a nilable
        // return.
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_return_core(class_name, method);
        }
        self.chain_method_lookup(class_name, method)
            .and_then(|(ret, _, nilable)| {
                self.resolve_call_site_return(ret, class_name).map(|c| (c, nilable))
            })
    }

    /// Resolve the RETURN class of `class_name#method` **when called with a
    /// block**, over the flattened ancestor chain — the block-overload return
    /// the reference selects via `block_required: true` (`rbs_dispatch.rb`).
    ///
    /// Returns `Some(class)` only when the method (or an alias of it, e.g.
    /// `Hash#select -> filter`) declares a block-bearing overload whose return
    /// is a resolvable concrete class. A `self`-returning block overload
    /// (`Array#each { } -> self`, `Kernel#tap { } -> self`) resolves to
    /// `class_name` itself (the receiver's own class). `None` ⇒ the block form
    /// isn't precisely modeled (no block overload, or a generic/union/void/
    /// unknown return) ⇒ the caller declines to `Dynamic` (zero-FP).
    pub fn method_return_with_block(&self, class_name: &str, method: &str) -> Option<&'static str> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        // rigor-rs#1333: see `method_return` — route whenever a qualified
        // entry exists, so a namespaced core twin cannot leak a block return.
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_return_with_block(class_name, method);
        }
        let target = match self.classes.get_key_value(class_name) {
            Some((&key, _)) => self.resolve_method_on_key(MethodTable::Short, key, method),
            None => {
                let (chain, _) = self.ancestors(class_name);
                self.resolve_method_on_chain(MethodTable::Short, &chain, method)
            }
        }?;
        let ret = self.resolved_block_return(target)?;
        if ret == SELF_RETURN {
            // `self` block return ⇒ the receiver type itself. Hand back the
            // receiver's interned `&'static` name (matching the stored key) only
            // when the index actually models the class, so the result
            // round-trips to a Nominal the rules can witness against.
            self.classes.get_key_value(class_name).map(|(&k, _)| k)
        } else {
            Some(ret)
        }
    }

    /// rigor-rs#140 (upstream rigor#1105): the flattened ancestor names of
    /// `class_name` (itself first), or `None` when the class is unknown or the
    /// chain is INCOMPLETE — an unresolvable ancestor must never read as
    /// absent (the same conservative gate [`Self::class_has_method`] applies).
    /// Used by the exactly-once block-timing proof, which asks every ancestor
    /// whether a project reopening patched the method under it.
    /// ADR-17 `pre_eval:` (upstream #1708) — the owners a CLASS OBJECT's method
    /// lookup walks, as `(owner, singleton side)`: the singleton side of the
    /// class and of each superclass, the instance side of every module an
    /// `extend` adds there (with its ancestors), then the instance side of
    /// `Class` and its ancestors. The reference reads the same set off RBS's
    /// singleton definition (`RbsLoader#singleton_ancestors_for`); a module's
    /// object is a `Module`, so `Class` is one owner more than its chain holds
    /// (the read only declines). `None` when the class is unknown or any part
    /// of the chain is not loaded.
    pub fn singleton_ancestor_owners(&self, class_name: &str) -> Option<Vec<(&'static str, bool)>> {
        if !self.classes.contains_key(class_name) {
            return None;
        }
        let mut out: Vec<(&'static str, bool)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let (&key, entry) = self.classes.get_key_value(name)?;
            if !seen.insert(key) {
                break;
            }
            out.push((key, true));
            for &module in &entry.extends {
                let (chain, complete) = self.ancestors(module);
                if !complete {
                    return None;
                }
                out.extend(chain.into_iter().map(|c| (c, false)));
            }
            cur = entry.superclass;
        }
        let (chain, complete) = self.ancestors("Class");
        if !complete {
            return None;
        }
        out.extend(chain.into_iter().map(|c| (c, false)));
        Some(out)
    }

    pub fn ancestor_names(&self, class_name: &str) -> Option<Vec<&'static str>> {
        if !self.classes.contains_key(class_name) {
            return None;
        }
        let (chain, complete) = self.ancestors(class_name);
        complete.then_some(chain)
    }

    /// rigor-rs#140 (upstream rigor#1105): the FIRST ancestor on `class_name`'s
    /// flattened chain that DIRECTLY declares `method` — its own `methods`
    /// table or an instance `alias` — or `None` when the class is unknown, the
    /// chain is incomplete, or no ancestor declares it. This is the resolved
    /// declaration's OWNER, the fact the reference's `defined_in` check
    /// (`BlockCallTiming.exactly_once_owner?`) gates on: `Array#tap` resolves
    /// to `Kernel`, while a class that overrides `tap` itself reports that
    /// class, never Kernel.
    pub fn declaring_ancestor(&self, class_name: &str, method: &str) -> Option<&'static str> {
        if !self.classes.contains_key(class_name) {
            return None;
        }
        let (chain, complete) = self.ancestors(class_name);
        if !complete {
            return None;
        }
        chain.into_iter().find(|anc| {
            self.classes.get(anc).is_some_and(|entry| {
                entry.methods.contains_key(method) || entry.aliases.contains_key(method)
            })
        })
    }

    /// rigor-rs#1113: the first entry on `class_name`'s instance chain that
    /// declares `method` (def, alias or attribute), and whether it marks it
    /// private. A truncated chain still answers for the prefix it walked.
    pub fn instance_declaration(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        let (chain, table) = if self.prefers_qualified_return(class_name) {
            (self.qualified_ancestors_prefix(class_name), &self.qualified)
        } else {
            (self.ancestors(class_name).0, &self.classes)
        };
        chain.into_iter().find_map(|anc| {
            let entry = table.get(anc)?;
            (entry.methods.contains_key(method)
                || entry.aliases.contains_key(method)
                || entry.attr_methods.contains(method))
            .then(|| {
                // An alias has its target's visibility; `initialize` is
                // private however it is written.
                let target = entry.aliases.get(method).copied().unwrap_or(method);
                let private = method == "initialize"
                    || entry.private_methods.contains(method)
                    || entry.private_methods.contains(target);
                (anc, private)
            })
        })
    }

    /// `nil?` on an RBS-known class (rigor-rs#1237): `Some(answer)` when the
    /// resolved declaration is core `Kernel#nil?` (`false`) or `NilClass#nil?`
    /// (`true`). `None` for any other owner, a `BasicObject` descendant with
    /// no `nil?` at all, or an incomplete chain.
    pub fn core_nil_answer(&self, name: &str, singleton: bool) -> Option<bool> {
        let core = |owner: &str| match owner {
            "Kernel" => Some(false),
            "NilClass" => Some(true),
            _ => None,
        };
        if singleton {
            return match self.singleton_ancestor_owners(name) {
                Some(owners) => owners
                    .into_iter()
                    .find(|&(owner, own_singleton)| {
                        if own_singleton {
                            self.singleton_declared_own(owner, "nil?")
                        } else {
                            self.instance_declared_own(owner, "nil?")
                        }
                    })
                    .and_then(|(owner, _)| core(owner)),
                None => (!self.classes.contains_key(name)
                    && !self.singleton_declared_own(name, "nil?"))
                .then_some(false),
            };
        }
        if self.classes.contains_key(name) {
            if !self.ancestors(name).1 {
                return None;
            }
            return match self.declaring_ancestor(name, "nil?") {
                Some(owner) => core(owner),
                None => self.is_module(name).then_some(false),
            };
        }
        let (chain, complete) = self.qualified_ancestors(name);
        if !complete {
            return None;
        }
        match chain.into_iter().find(|anc| self.instance_declared_own(anc, "nil?")) {
            Some(owner) => core(owner),
            None => self.is_qualified_module(name).then_some(false),
        }
    }

    /// The concrete non-nilable RBS instance return for `class_name#method`,
    /// over the same qualified-preferred chain and alias resolution as
    /// [`Self::instance_declaration`]. Every overload must agree on the return
    /// shape; any other shape (`void`, `self`, `instance`, `untyped`, optional,
    /// union, tuple, alias, …) declines. rigor-rs#1241.
    pub fn concrete_instance_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<RbsConcreteReturn> {
        self.concrete_instance_return_for(class_name, method, Some(0), false)
    }

    /// The call-shape-aware twin of [`Self::concrete_instance_return`]
    /// (rigor-rs#1258). Keeps the #1241 all-overloads-agree concrete answer,
    /// then falls back to the selected overloads' truthiness: a return the port
    /// cannot intern (`Time`, a union, alias, tuple/record/proc/singleton,
    /// `self`/`instance`, or agreeing truthy overloads) answers
    /// [`RbsConcreteReturn::Truthy`] / [`RbsConcreteReturn::Falsey`] so branch
    /// certainty narrows like the reference. `arg_count: None` (an imprecise
    /// call shape) requires every overload to agree.
    pub fn concrete_instance_return_for(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
    ) -> Option<RbsConcreteReturn> {
        self.concrete_instance_return_for_call(class_name, method, arg_count, has_block, None)
    }

    /// Argument-type-aware twin of [`Self::concrete_instance_return_for`]
    /// (rigor-rs#1311): `arg_classes` carries the concrete argument classes
    /// when every positional argument is known, so an overload selected by
    /// argument type (`(Integer) -> Time | (String) -> nil`) answers its own
    /// return truthiness instead of requiring every same-arity overload to
    /// agree. `None` keeps the arity-only agreement discipline.
    pub fn concrete_instance_return_for_call(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
    ) -> Option<RbsConcreteReturn> {
        self.concrete_instance_return_for_call_with_receiver_args(
            class_name,
            method,
            arg_count,
            has_block,
            arg_classes,
            &[],
        )
    }

    /// Receiver-type-argument-aware twin of
    /// [`Self::concrete_instance_return_for_call`]: `Box[top]` supplies
    /// `T = top` to the generic class's method return before its truthiness
    /// and exact-carrier translation (rigor-rs#1351). An empty slice is the
    /// no-type-argument receiver the older callers use.
    pub fn concrete_instance_return_for_call_with_receiver_args(
        &self,
        class_name: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        receiver_type_args: &[RbsConstantShape],
    ) -> Option<RbsConcreteReturn> {
        self.concrete_instance_return_for_call_with_receiver_args_and_binding(
            class_name,
            method,
            arg_count,
            has_block,
            arg_classes,
            None,
            receiver_type_args,
            true,
        )
    }

    /// [`Self::concrete_instance_return_for_call_with_receiver_args`] with the
    /// reference's `arg_binding_permitted?` gate (rigor-rs#1372): when the
    /// project defines the method in source, method type variables are not
    /// bound from arguments (receiver class type arguments still are).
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
        let qualified = self.prefers_qualified_return(class_name);
        // A definition the reference cannot build has no RBS surface at all
        // (`instance_definition` is nil), so no signature return answers.
        // rigor-rs#1269: an incomplete port ancestor walk is not by itself a
        // build failure (interfaces and class/module aliases resolve on the
        // reference); only a known build failure declines here.
        if !self.instance_definition_buildable(class_name) {
            return None;
        }
        let (chain, _) = self.instance_chain(class_name);
        let (_definer, overloads, via_alias, merged) =
            self.instance_overloads_with_definer(class_name, &chain, method, qualified)?;
        for ov in &overloads {
            // The reference reads the `return:` override off the member's own
            // annotations; an alias does not carry its target's annotation.
            if ov.return_override && !via_alias {
                return None;
            }
        }
        // The #1241 concrete answer: every overload agrees on an internable
        // class / literal / bool. Keep its exact shape so chained dispatch is
        // unchanged. A return carrying a type variable (generic class/method
        // return, rigor-rs#1351) or a union that reaches an alias (F1's
        // `(ali & String) | bot`) is translated through the alias/type-var
        // aware walk; the long-standing top-level shapes keep the flat match.
        let mut agreed: Option<RbsConcreteReturn> = None;
        let mut exact = true;
        for ov in &overloads {
            let vars = self.shape_type_vars(
                class_name,
                receiver_type_args,
                Some(ov),
                arg_classes,
                arg_binding_permitted,
            );
            let this = if Self::shape_needs_exact_translation(&ov.return_shape) {
                match self.shape_concrete_depth(&ov.return_shape, 0, &vars) {
                    RbsConcreteShape::Concrete(ret) => Some(ret),
                    _ => None,
                }
            } else {
                match &ov.return_shape {
                    RbsConstantShape::ClassInstance(name, _) => {
                        // `retained_const_type` already resolved the name
                        // lexically (an absolute `::Name` keeps its root
                        // spelling). Re-running the member resolver here would
                        // re-resolve a root `String` against the enclosing
                        // namespace (`App::String`, #1253).
                        if !self.qualified.contains_key(name)
                            && !self.classes.contains_key(name)
                        {
                            None
                        } else {
                            Some(RbsConcreteReturn::Class(name))
                        }
                    }
                    RbsConstantShape::Literal(scalar) => {
                        Some(RbsConcreteReturn::Literal(scalar.clone()))
                    }
                    RbsConstantShape::Bool => Some(RbsConcreteReturn::Bool),
                    RbsConstantShape::Nil => Some(RbsConcreteReturn::Literal(
                        rigor_types::Scalar::Nil,
                    )),
                    _ => None,
                }
            };
            let Some(this) = this else {
                exact = false;
                break;
            };
            match &agreed {
                Some(prev) if *prev != this => {
                    exact = false;
                    break;
                }
                Some(_) => {}
                None => agreed = Some(this),
            }
        }
        let optimistic_all = !overloads.is_empty()
            && overloads.iter().all(|ov| ov.implicitly_returns_nil);
        if exact {
            if let Some(answer) = agreed {
                return Some(answer.optimistic(optimistic_all));
            }
        }
        // Otherwise select the overloads matching this call shape: if they
        // agree on a concrete return, answer it (rigor-rs#1368 — a merged
        // overloading continuation selects per argument); else carry their
        // truthiness (rigor-rs#1258).
        let selected = self.select_overloads_for_shape(
            class_name,
            &overloads,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            self.project_sig_owns_instance_method(class_name, method),
        );
        if merged {
            let mut selected_ret: Option<RbsConcreteReturn> = None;
            let mut selected_exact = true;
            for ov in &selected {
                let vars = self.shape_type_vars(
                    class_name,
                    receiver_type_args,
                    Some(ov),
                    arg_classes,
                    arg_binding_permitted,
                );
                let this = if Self::shape_needs_exact_translation(&ov.return_shape) {
                    match self.shape_concrete_depth(&ov.return_shape, 0, &vars) {
                        RbsConcreteShape::Concrete(ret) => Some(ret),
                        _ => None,
                    }
                } else {
                    match &ov.return_shape {
                        RbsConstantShape::ClassInstance(name, _) => {
                            if !self.qualified.contains_key(name)
                                && !self.classes.contains_key(name)
                            {
                                None
                            } else {
                                Some(RbsConcreteReturn::Class(name))
                            }
                        }
                        RbsConstantShape::Literal(scalar) => {
                            Some(RbsConcreteReturn::Literal(scalar.clone()))
                        }
                        RbsConstantShape::Bool => Some(RbsConcreteReturn::Bool),
                        RbsConstantShape::Nil => Some(RbsConcreteReturn::Literal(
                            rigor_types::Scalar::Nil,
                        )),
                        _ => None,
                    }
                };
                let Some(this) = this else {
                    selected_exact = false;
                    break;
                };
                match &selected_ret {
                    Some(prev) if *prev != this => {
                        selected_exact = false;
                        break;
                    }
                    Some(_) => {}
                    None => selected_ret = Some(this),
                }
            }
            let optimistic_selected = !selected.is_empty()
                && selected.iter().all(|ov| ov.implicitly_returns_nil);
            if selected_exact {
                if let Some(answer) = selected_ret {
                    return Some(answer.optimistic(optimistic_selected));
                }
            }
        }
        let optimistic_selected = !selected.is_empty()
            && selected.iter().all(|ov| ov.implicitly_returns_nil);
        // rigor-rs#1391: a project-sig overload the selector proved returns
        // `nil` is the nil constant, not a falsey marker over untyped. The
        // marker takes the false branch of a ternary but does not fold the
        // condition, and a later call on the value stays silent where the
        // reference reports `for nil`. Only a proven strict accept, a generic
        // type-argument `maybe`, or a bare-class pass hit qualifies — a
        // literal/interface `maybe` the reference does not fold must stay a
        // marker (finding 5).
        if self.project_sig_owns_instance_method(class_name, method)
            && selected.len() == 1
            && arg_count.is_some_and(|n| {
                arg_classes.is_some_and(|classes| {
                    self.nil_constant_selection(selected[0], classes, arg_shapes, n)
                })
            })
        {
            return Some(
                RbsConcreteReturn::Literal(rigor_types::Scalar::Nil)
                    .optimistic(optimistic_selected),
            );
        }
        let mut truth: Option<bool> = None;
        let mut failed_class = false;
        for ov in selected {
            let vars = self.shape_type_vars(
                class_name,
                receiver_type_args,
                Some(ov),
                arg_classes,
                arg_binding_permitted,
            );
            let evidence = self.shape_evidence(&ov.return_shape, &vars);
            let t = evidence.truthiness()?;
            failed_class |= evidence.failed_class();
            match truth {
                Some(prev) if prev != t => return None,
                _ => truth = Some(t),
            }
        }
        match truth {
            Some(true) if failed_class => {
                Some(RbsConcreteReturn::TruthyWithFailedClass.optimistic(optimistic_selected))
            }
            Some(false) if failed_class => {
                Some(RbsConcreteReturn::FalseyWithFailedClass.optimistic(optimistic_selected))
            }
            Some(true) => Some(RbsConcreteReturn::Truthy.optimistic(optimistic_selected)),
            Some(false) => Some(RbsConcreteReturn::Falsey.optimistic(optimistic_selected)),
            None => None,
        }
    }

    /// The SINGLETON twin of
    /// [`Self::concrete_instance_return_for_call_with_receiver_args_and_binding`]
    /// (rigor-rs#1381): a project-sig class object's RBS return, exact when the
    /// port can name it and otherwise its truthiness (`Comparable`, an
    /// intersection, a record alias, `self`, ...). Gated to project-sig
    /// classes so core singleton block/implicit-self dispatch keeps its
    /// existing path.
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
        if !self.is_project_sig_class(class_name)
            && !self.is_qualified_project_sig_class(class_name)
        {
            return None;
        }
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        let overloads = self.qualified_singleton_method_overloads(class_name, method)?;
        if overloads.iter().any(|ov| ov.return_override) {
            return None;
        }
        let mut agreed: Option<RbsConcreteReturn> = None;
        let mut exact = true;
        for ov in &overloads {
            let vars = self.shape_type_vars(
                class_name,
                receiver_type_args,
                Some(ov),
                arg_classes,
                arg_binding_permitted,
            );
            let this = if Self::shape_needs_exact_translation(&ov.return_shape) {
                match self.shape_concrete_depth(&ov.return_shape, 0, &vars) {
                    RbsConcreteShape::Concrete(ret) => Some(ret),
                    _ => None,
                }
            } else {
                match &ov.return_shape {
                    RbsConstantShape::ClassInstance(name, _) => {
                        if !self.qualified.contains_key(name)
                            && !self.classes.contains_key(name)
                        {
                            None
                        } else {
                            Some(RbsConcreteReturn::Class(name))
                        }
                    }
                    RbsConstantShape::Literal(scalar) => {
                        Some(RbsConcreteReturn::Literal(scalar.clone()))
                    }
                    RbsConstantShape::Bool => Some(RbsConcreteReturn::Bool),
                    RbsConstantShape::Nil => Some(RbsConcreteReturn::Literal(
                        rigor_types::Scalar::Nil,
                    )),
                    _ => None,
                }
            };
            let Some(this) = this else {
                exact = false;
                break;
            };
            match &agreed {
                Some(prev) if *prev != this => {
                    exact = false;
                    break;
                }
                Some(_) => {}
                None => agreed = Some(this),
            }
        }
        let optimistic_all = !overloads.is_empty()
            && overloads.iter().all(|ov| ov.implicitly_returns_nil);
        if exact {
            if let Some(answer) = agreed {
                return Some(answer.optimistic(optimistic_all));
            }
        }
        let selected = self.select_overloads_for_shape(
            class_name,
            &overloads,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            self.project_sig_owns_singleton_method(class_name, method),
        );
        let optimistic_selected = !selected.is_empty()
            && selected.iter().all(|ov| ov.implicitly_returns_nil);
        let mut truth: Option<bool> = None;
        let mut failed_class = false;
        for ov in selected {
            let vars = self.shape_type_vars(
                class_name,
                receiver_type_args,
                Some(ov),
                arg_classes,
                arg_binding_permitted,
            );
            let evidence = self.shape_evidence(&ov.return_shape, &vars);
            let t = evidence.truthiness()?;
            failed_class |= evidence.failed_class();
            match truth {
                Some(prev) if prev != t => return None,
                _ => truth = Some(t),
            }
        }
        match truth {
            Some(true) if failed_class => {
                Some(RbsConcreteReturn::TruthyWithFailedClass.optimistic(optimistic_selected))
            }
            Some(false) if failed_class => {
                Some(RbsConcreteReturn::FalseyWithFailedClass.optimistic(optimistic_selected))
            }
            Some(true) => Some(RbsConcreteReturn::Truthy.optimistic(optimistic_selected)),
            Some(false) => Some(RbsConcreteReturn::Falsey.optimistic(optimistic_selected)),
            None => None,
        }
    }

    /// Whether an overload return shape needs the alias/type-variable-aware
    /// exact walk: a return mentioning a type variable (generic class/method
    /// return, rigor-rs#1351) or a top-level union that reaches an alias
    /// (`(ali & String) | bot`). Other shapes keep the legacy flat exact match
    /// and truthiness fallback.
    fn shape_needs_exact_translation(shape: &RbsConstantShape) -> bool {
        fn has_variable(shape: &RbsConstantShape) -> bool {
            match shape {
                RbsConstantShape::Variable(_) => true,
                RbsConstantShape::ClassInstance(_, args)
                | RbsConstantShape::Alias(_, args)
                | RbsConstantShape::Union(args)
                | RbsConstantShape::Intersection(args)
                | RbsConstantShape::Tuple(args) => args.iter().any(has_variable),
                RbsConstantShape::Optional(inner) => has_variable(inner),
                RbsConstantShape::Record(fields) => {
                    fields.iter().any(|(_, ty, _)| has_variable(ty))
                }
                RbsConstantShape::ClassSingleton(_)
                | RbsConstantShape::Literal(_)
                | RbsConstantShape::Proc
                | RbsConstantShape::Nil
                | RbsConstantShape::Bool
                | RbsConstantShape::SelfType
                | RbsConstantShape::InstanceType
                | RbsConstantShape::Top
                | RbsConstantShape::Bot
                | RbsConstantShape::Unknown => false,
            }
        }
        fn has_alias(shape: &RbsConstantShape) -> bool {
            match shape {
                RbsConstantShape::Alias(_, _) => true,
                RbsConstantShape::ClassInstance(_, args)
                | RbsConstantShape::Union(args)
                | RbsConstantShape::Intersection(args)
                | RbsConstantShape::Tuple(args) => args.iter().any(has_alias),
                RbsConstantShape::Optional(inner) => has_alias(inner),
                RbsConstantShape::Record(fields) => {
                    fields.iter().any(|(_, ty, _)| has_alias(ty))
                }
                RbsConstantShape::Variable(_)
                | RbsConstantShape::ClassSingleton(_)
                | RbsConstantShape::Literal(_)
                | RbsConstantShape::Proc
                | RbsConstantShape::Nil
                | RbsConstantShape::Bool
                | RbsConstantShape::SelfType
                | RbsConstantShape::InstanceType
                | RbsConstantShape::Top
                | RbsConstantShape::Bot
                | RbsConstantShape::Unknown => false,
            }
        }
        has_variable(shape)
            || matches!(shape, RbsConstantShape::Union(_)) && has_alias(shape)
    }

    /// The type-variable bindings in scope for one overload: the receiver
    /// class's declared type parameters zipped with its type arguments, plus
    /// any method type parameter bound directly from a positional argument's
    /// class (`[X] (X) -> ...` called with `nil`).
    fn shape_type_vars(
        &self,
        class_name: &str,
        receiver_type_args: &[RbsConstantShape],
        overload: Option<&OverloadSignature>,
        arg_classes: Option<&[&str]>,
        arg_binding_permitted: bool,
    ) -> Vec<(&'static str, RbsConstantShape)> {
        let mut vars: Vec<(&'static str, RbsConstantShape)> = Vec::new();
        // The port only threads receiver/method type arguments for project
        // `sig/` classes (rigor-rs#1351); core generic methods keep the
        // pre-existing unbound-variable truthiness so unrelated redefinition
        // and dispatch behavior does not drift.
        if !self.is_project_sig_class(class_name)
            && !self.is_qualified_project_sig_class(class_name)
        {
            return vars;
        }
        if let Some(params) = self.class_type_param_names(class_name) {
            for (name, arg) in params.iter().zip(receiver_type_args) {
                vars.push((*name, arg.clone()));
            }
        }
        let receiver_bound = vars.len();
        if !arg_binding_permitted {
            return vars;
        }
        if let (Some(ov), Some(classes)) = (overload, arg_classes) {
            let params = ov
                .required_positionals
                .iter()
                .chain(ov.optional_positionals.iter());
            for (param, class) in params.zip(classes) {
                if let RetainedParamType::Variable(name) = param {
                    if vars[..receiver_bound].iter().any(|(n, _)| *n == *name) {
                        continue;
                    }
                    let bound = Self::arg_class_shape(class);
                    if let Some(entry) =
                        vars[receiver_bound..].iter_mut().find(|(n, _)| *n == *name)
                    {
                        entry.1 = RbsConstantShape::union_of([entry.1.clone(), bound]);
                    } else {
                        vars.push((*name, bound));
                    }
                }
            }
        }
        vars
    }

    /// The RBS type variable substitution for a positional argument class
    /// (`nil`'s `NilClass` is falsey, `false`'s `FalseClass` falsey, every
    /// other concrete class is a truthy nominal).
    fn arg_class_shape(class: &str) -> RbsConstantShape {
        match class {
            "NilClass" => RbsConstantShape::Nil,
            "FalseClass" => {
                RbsConstantShape::Literal(rigor_types::Scalar::Bool(false))
            }
            "TrueClass" => RbsConstantShape::Literal(rigor_types::Scalar::Bool(true)),
            _ => RbsConstantShape::ClassInstance(intern(class), Vec::new()),
        }
    }

    /// Mirror the reference `OverloadSelector`'s arity / block-shape / argument
    /// class filter enough to pick which overload(s) answer a condition
    /// (rigor-rs#1258, #1311, #1352): the reference reorders by receiver
    /// affinity, then its strict pass picks the FIRST overload whose engaged
    /// positional params are strictly typed and accept the precise arguments;
    /// with no strict match the gradual pass picks the first match (for precise
    /// arguments) or every match (an imprecise argument joins them). A block
    /// call engages block-declaring overloads first, falling back to
    /// block-ignorable ones; with no match the reference's `no_match_fallback`
    /// picks the first non-block-required overload (else the first).
    ///
    /// rigor-rs#1352 review: a single overload is returned ONLY when the pick
    /// is proven, except the project-sig arms below. Pass 0
    /// (`find_proven_overload`) and the alias half of pass 1.5 are not ported,
    /// and rest/trailing param types are not retained, so an unproven pick
    /// (undecidable param shape, engaged rest/trailing param, declared-order
    /// vs affinity-order disagreement, or multiple gradual matches with no
    /// strict match) returns every match and lets the caller require agreement
    /// as master did.
    ///
    /// rigor-rs#1391: on a method the project `sig/` owns, two oracle passes
    /// the review measured are ported and nothing else.
    /// - A strictly typed overload whose only doubt is its generic type
    ///   arguments (`Box` against `(Box[Integer])`, a `maybe`) still wins over
    ///   an `untyped` sibling, as the reference strict pass does.
    /// - When no strictly typed overload accepts even as `maybe`, pass 1.5
    ///   (`alias_param_accepts?`) compares the bare class name, so
    ///   `Range[Float]` still selects `(Range[Integer])` over `(untyped)`.
    ///   Alias arms (`int`, `string`, …) stay unported. The pass runs after
    ///   the strict pass, and only inside the block-declaring set on a block
    ///   call, so a precise overload is not lost to a wider bare name and a
    ///   block overload is not lost to a block-less fallback.
    #[allow(clippy::too_many_arguments)]
    fn select_overloads_for_shape<'a>(
        &self,
        class_name: &str,
        overloads: &'a [OverloadSignature],
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
        project_owned: bool,
    ) -> Vec<&'a OverloadSignature> {
        if arg_count.is_none() {
            return overloads.iter().collect();
        }
        let n = arg_count.unwrap_or(0);
        let ordered = self.receiver_affinity_order(overloads, class_name);
        let precise = arg_classes.is_some() || n == 0;
        let empty: [&str; 0] = [];
        let concrete_classes: Option<&[&str]> = if n == 0 && arg_classes.is_none() {
            Some(&empty)
        } else {
            arg_classes.filter(|classes| classes.len() == n)
        };
        let concrete_shapes: Option<&[RbsConstantShape]> = arg_shapes
            .filter(|shapes| concrete_classes.is_some_and(|classes| shapes.len() == classes.len()));
        let matches_for = |order: &[&'a OverloadSignature],
                           allow: &dyn Fn(&OverloadSignature) -> bool|
         -> Vec<&'a OverloadSignature> {
            order
                .iter()
                .copied()
                .filter(|ov| {
                    allow(ov)
                        && !ov.has_required_keywords
                        && Self::overload_arity_admits(ov, n)
                        && concrete_classes.is_none_or(|classes| {
                            self.overload_acceptance(ov, classes, concrete_shapes)
                                != SelectorAcceptance::No
                        })
                })
                .collect()
        };
        // A block-bearing call engages block-declaring overloads first
        // (required OR optional), including pass 1.5; only when that set
        // admits nothing does it retry treating the block as ignorable.
        if has_block {
            let block_pool: Vec<&OverloadSignature> =
                ordered.iter().copied().filter(|ov| ov.has_block).collect();
            let block_gradual = matches_for(&ordered, &|ov| ov.has_block);
            if let Some(picked) = self.finish_shape_pool(
                overloads,
                &block_pool,
                block_gradual,
                n,
                precise,
                concrete_classes,
                concrete_shapes,
                project_owned,
            ) {
                return picked;
            }
            let ignorable_pool: Vec<&OverloadSignature> = ordered
                .iter()
                .copied()
                .filter(|ov| !ov.block_required)
                .collect();
            let ignorable_gradual = matches_for(&ordered, &|ov| !ov.block_required);
            if let Some(picked) = self.finish_shape_pool(
                overloads,
                &ignorable_pool,
                ignorable_gradual,
                n,
                precise,
                concrete_classes,
                concrete_shapes,
                project_owned,
            ) {
                return picked;
            }
            return self.shape_no_match_fallback(&ordered, true, n);
        }
        let pool: Vec<&OverloadSignature> = ordered
            .iter()
            .copied()
            .filter(|ov| !ov.block_required)
            .collect();
        let gradual = matches_for(&ordered, &|ov| !ov.block_required);
        if let Some(picked) = self.finish_shape_pool(
            overloads,
            &pool,
            gradual,
            n,
            precise,
            concrete_classes,
            concrete_shapes,
            project_owned,
        ) {
            return picked;
        }
        self.shape_no_match_fallback(&ordered, false, n)
    }

    /// The reference strict pass, then (project-sig only) the generic-maybe
    /// single pick and pass 1.5. `None` means this pool admits nothing, so a
    /// block call can retry with the block ignored.
    #[allow(clippy::too_many_arguments)]
    fn finish_shape_pool<'a>(
        &self,
        declared: &'a [OverloadSignature],
        pool: &[&'a OverloadSignature],
        gradual: Vec<&'a OverloadSignature>,
        n: usize,
        precise: bool,
        classes: Option<&[&str]>,
        shapes: Option<&[RbsConstantShape]>,
        project_owned: bool,
    ) -> Option<Vec<&'a OverloadSignature>> {
        if !precise {
            return (!gradual.is_empty()).then_some(gradual);
        }
        let Some(classes) = classes else {
            return (!gradual.is_empty()).then_some(gradual);
        };
        if let Some(pick) = self.proven_strict_yes(&gradual, n, classes, shapes) {
            // Declared order and affinity order must name the same overload.
            // A disagreement is not proven; keep every gradual match.
            let declared_strict = declared.iter().find(|ov| {
                gradual.iter().any(|m| std::ptr::eq(*m, *ov))
                    && self.overload_params_strict(ov, n)
            });
            if declared_strict.is_some_and(|ov| std::ptr::eq(ov, pick)) {
                return Some(vec![pick]);
            }
        }
        if project_owned {
            let strict_live: Vec<&OverloadSignature> = gradual
                .iter()
                .copied()
                .filter(|ov| {
                    self.overload_params_strict(ov, n)
                        && !Self::rest_or_trailing_engaged(ov, n)
                })
                .collect();
            // The reference strict pass takes a `maybe`. One generic whose
            // class matches and whose type arguments are the only doubt beats
            // an `untyped` sibling (`Box` against `(Box[Integer]) |
            // (untyped)`). Two such generics stay joined (`Box[Integer] |
            // Box[String]` against a raw `Box`): the reference's contested
            // join, and a single pick would fold a condition it does not.
            if strict_live.len() == 1
                && self.generic_type_arg_maybe(strict_live[0], classes, shapes)
            {
                return Some(vec![strict_live[0]]);
            }
            let any_strict = gradual
                .iter()
                .any(|ov| self.overload_params_strict(ov, n));
            if !any_strict {
                if let Some(hit) = self.bare_class_overload(pool, classes, n) {
                    return Some(vec![hit]);
                }
            }
        }
        if gradual.is_empty() {
            None
        } else {
            Some(gradual)
        }
    }

    /// First affinity-order overload whose engaged params are strictly typed
    /// and accept every argument with `Yes`, or `None`.
    fn proven_strict_yes<'a>(
        &self,
        matches: &[&'a OverloadSignature],
        n: usize,
        classes: &[&str],
        shapes: Option<&[RbsConstantShape]>,
    ) -> Option<&'a OverloadSignature> {
        matches.iter().copied().find(|ov| {
            self.overload_params_strict(ov, n)
                && self.overload_acceptance(ov, classes, shapes) == SelectorAcceptance::Yes
        })
    }

    /// The reference `block_call_fallback` / first-overload fallback when no
    /// pool admitted the call.
    fn shape_no_match_fallback<'a>(
        &self,
        ordered: &[&'a OverloadSignature],
        has_block: bool,
        n: usize,
    ) -> Vec<&'a OverloadSignature> {
        if has_block && ordered.iter().any(|ov| ov.has_block) {
            let admitted: Vec<&OverloadSignature> = ordered
                .iter()
                .copied()
                .filter(|ov| ov.has_block && Self::overload_arity_admits(ov, n))
                .collect();
            return match admitted.first() {
                Some(first)
                    if admitted
                        .iter()
                        .all(|ov| ov.return_form == first.return_form) =>
                {
                    vec![*first]
                }
                _ => Vec::new(),
            };
        }
        ordered
            .iter()
            .copied()
            .find(|ov| !ov.block_required)
            .or_else(|| ordered.first().copied())
            .into_iter()
            .collect()
    }

    /// Whether `method` is declared on a project-`sig/` class (not inherited
    /// from a core ancestor). The #1391 passes must not retune core overloads
    /// reached through a project receiver.
    fn project_sig_owns_instance_method(&self, class_name: &str, method: &str) -> bool {
        self.instance_declaration(class_name, method)
            .is_some_and(|(definer, _)| {
                self.is_project_sig_class(definer)
                    || self.is_qualified_project_sig_class(definer)
            })
    }

    fn project_sig_owns_singleton_method(&self, class_name: &str, method: &str) -> bool {
        (self.is_project_sig_class(class_name)
            || self.is_qualified_project_sig_class(class_name))
            && self.singleton_declared_own(class_name, method)
    }

    /// Whether a single selected overload is the reference's nil answer:
    /// a strict `yes`, a generic type-argument `maybe`, or a type-argument
    /// `no` that pass 1.5 still accepts by bare class name.
    fn nil_constant_selection(
        &self,
        ov: &OverloadSignature,
        classes: &[&str],
        shapes: Option<&[RbsConstantShape]>,
        n: usize,
    ) -> bool {
        if !matches!(
            ov.return_shape,
            RbsConstantShape::Nil | RbsConstantShape::Literal(rigor_types::Scalar::Nil)
        ) {
            return false;
        }
        if self.overload_params_strict(ov, n)
            && self.overload_acceptance(ov, classes, shapes) == SelectorAcceptance::Yes
        {
            return true;
        }
        if self.generic_type_arg_maybe(ov, classes, shapes) {
            return true;
        }
        self.overload_acceptance(ov, classes, shapes) == SelectorAcceptance::No
            && self.overload_bare_class_accepts(ov, classes, n)
    }

    fn rest_or_trailing_engaged(ov: &OverloadSignature, n: usize) -> bool {
        if n < ov.required_positionals.len() {
            return false;
        }
        let needed = n - ov.required_positionals.len();
        ov.has_trailing_positionals
            || (ov.has_rest_positionals && needed > ov.optional_positionals.len())
    }

    /// `Maybe` solely because a class-matching generic's type arguments are
    /// not proven (`Box` against `Box[Integer]`, a range literal whose
    /// endpoints were not supplied). A literal, interface, alias, or unknown
    /// class ordering is not this shape.
    fn generic_type_arg_maybe(
        &self,
        ov: &OverloadSignature,
        classes: &[&str],
        shapes: Option<&[RbsConstantShape]>,
    ) -> bool {
        if self.overload_acceptance(ov, classes, shapes) != SelectorAcceptance::Maybe {
            return false;
        }
        if classes.len() < ov.required_positionals.len() {
            return false;
        }
        let needed = classes.len() - ov.required_positionals.len();
        let optional_taken = needed.min(ov.optional_positionals.len());
        let engaged: Vec<&RetainedParamType> = ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter().take(optional_taken))
            .collect();
        engaged.len() == classes.len()
            && engaged.iter().zip(classes.iter()).all(|(param, arg)| {
                self.param_class_matches_with_type_args(param, arg)
            })
    }

    /// The param reduces to class instances that match `arg_class`, and at
    /// least one of them carries type arguments (the doubt pass 1 would not
    /// have if the instantiation were raw on the parameter side).
    fn param_class_matches_with_type_args(
        &self,
        param: &RetainedParamType,
        arg_class: &str,
    ) -> bool {
        match param {
            RetainedParamType::ClassInstance(name, type_args) => {
                !type_args.is_empty()
                    && matches!(
                        self.param_accepts_ordering(arg_class, name),
                        ClassOrdering::Equal | ClassOrdering::Subclass
                    )
            }
            RetainedParamType::Optional(inner) => {
                self.param_class_matches_with_type_args(inner, arg_class)
            }
            RetainedParamType::Union(members) => members.iter().any(|member| {
                self.param_class_matches_with_type_args(member, arg_class)
            }),
            _ => false,
        }
    }

    /// Pass 1.5 over `pool` (affinity order): the first overload whose every
    /// engaged positional param reduces to a bare class name that gradually
    /// accepts the argument. Type arguments are ignored. `untyped`, aliases,
    /// interfaces and literals do not reduce, so they cannot win this pass.
    fn bare_class_overload<'a>(
        &self,
        pool: &[&'a OverloadSignature],
        classes: &[&str],
        n: usize,
    ) -> Option<&'a OverloadSignature> {
        pool.iter()
            .copied()
            .find(|ov| self.overload_bare_class_accepts(ov, classes, n))
    }

    fn overload_bare_class_accepts(
        &self,
        ov: &OverloadSignature,
        classes: &[&str],
        n: usize,
    ) -> bool {
        if ov.has_required_keywords || !Self::overload_arity_admits(ov, n) {
            return false;
        }
        if Self::rest_or_trailing_engaged(ov, n) {
            return false;
        }
        if classes.len() < ov.required_positionals.len() {
            return false;
        }
        let needed = classes.len() - ov.required_positionals.len();
        let optional_taken = needed.min(ov.optional_positionals.len());
        let engaged: Vec<&RetainedParamType> = ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter().take(optional_taken))
            .collect();
        engaged.len() == classes.len()
            && engaged
                .iter()
                .zip(classes.iter())
                .all(|(param, arg)| self.param_bare_nominal_accepts(param, arg))
    }

    /// The reference `strict_nominal_names_for` + `alias_param_accepts?` for a
    /// class instance, optional, or union. An alias does not reduce (that arm
    /// of the pass is not ported).
    fn param_bare_nominal_accepts(&self, param: &RetainedParamType, arg_class: &str) -> bool {
        match Self::bare_nominal_names(param) {
            Some(names) if !names.is_empty() => names
                .iter()
                .any(|name| self.bare_name_accepts(name, arg_class)),
            _ => false,
        }
    }

    fn bare_nominal_names(param: &RetainedParamType) -> Option<Vec<&str>> {
        match param {
            RetainedParamType::ClassInstance(name, _) => {
                Some(vec![name.strip_prefix("::").unwrap_or(name)])
            }
            RetainedParamType::Optional(inner) => Self::bare_nominal_names(inner),
            RetainedParamType::Union(members) => {
                let mut names = Vec::new();
                for member in members {
                    names.extend(Self::bare_nominal_names(member)?);
                }
                Some(names)
            }
            _ => None,
        }
    }

    /// Gradual acceptance of a bare nominal against the argument class:
    /// `yes` or `maybe`, never a proven `no`. Mirrors
    /// `nominal_of(name).accepts(arg, mode: :gradual)` with the param's type
    /// arguments dropped.
    fn bare_name_accepts(&self, name: &str, arg_class: &str) -> bool {
        match self.param_accepts_ordering(arg_class, name) {
            ClassOrdering::Equal | ClassOrdering::Subclass | ClassOrdering::Unknown => true,
            ClassOrdering::Disjoint | ClassOrdering::Superclass => {
                !host_resolvable_class(arg_class)
            }
        }
    }

    fn overload_arity_admits(ov: &OverloadSignature, n: usize) -> bool {
        let min = ov.required_positionals.len() + usize::from(ov.has_trailing_positionals);
        n >= min && (ov.has_rest_positionals || n <= min + ov.optional_positionals.len())
    }

    /// The reference `OverloadSelector`'s `strictly_typed_params?` over the
    /// engaged positional params: every param is strict (no alias, interface,
    /// intersection, or `untyped` `Bases::Any`; optional/union recurse). Rest
    /// and trailing param types are not retained; an engaged one makes the
    /// overload's acceptance `Maybe`, which blocks a proven pick.
    fn overload_params_strict(&self, ov: &OverloadSignature, arg_count: usize) -> bool {
        if arg_count < ov.required_positionals.len() {
            return false;
        }
        let needed = arg_count - ov.required_positionals.len();
        let optional_taken = needed.min(ov.optional_positionals.len());
        ov.required_positionals
            .iter()
            .chain(ov.optional_positionals.iter().take(optional_taken))
            .all(Self::param_is_strict)
    }

    fn param_is_strict(param: &RetainedParamType) -> bool {
        match param {
            RetainedParamType::Alias(_, _)
            | RetainedParamType::Interface(_, _)
            | RetainedParamType::Intersection(_) => false,
            RetainedParamType::Optional(inner) => Self::param_is_strict(inner),
            RetainedParamType::Union(members) => members.iter().all(Self::param_is_strict),
            RetainedParamType::Other(written) => written.trim() != "untyped",
            RetainedParamType::ClassInstance(_, _)
            | RetainedParamType::Variable(_)
            | RetainedParamType::Tuple(_)
            | RetainedParamType::Bool
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_)
            | RetainedParamType::Literal(_) => true,
        }
    }

    /// The reference `ReceiverAffinity.reorder`: stable partition pulling
    /// forward every overload whose positional params all name the receiver's
    /// class or a proper RBS ancestor of it.
    fn receiver_affinity_order<'a>(
        &self,
        overloads: &'a [OverloadSignature],
        self_class: &str,
    ) -> Vec<&'a OverloadSignature> {
        let mut affinity: Vec<&OverloadSignature> = Vec::new();
        let mut other: Vec<&OverloadSignature> = Vec::new();
        for ov in overloads {
            if self.overload_has_receiver_affinity(ov, self_class) {
                affinity.push(ov);
            } else {
                other.push(ov);
            }
        }
        affinity.extend(other);
        affinity
    }

    fn overload_has_receiver_affinity(&self, ov: &OverloadSignature, self_class: &str) -> bool {
        if ov.has_trailing_positionals
            || (ov.required_positionals.is_empty() && ov.optional_positionals.is_empty())
        {
            return false;
        }
        ov.required_positionals
            .iter()
            .chain(&ov.optional_positionals)
            .all(|p| self.param_class_in_ancestry(p, self_class))
    }

    fn param_class_in_ancestry(&self, param: &RetainedParamType, self_class: &str) -> bool {
        match param {
            RetainedParamType::ClassInstance(name, _) => {
                let name = name.strip_prefix("::").unwrap_or(name);
                name == self_class
                    || matches!(
                        self.param_arg_ordering(self_class, name),
                        ClassOrdering::Subclass
                    )
            }
            RetainedParamType::Optional(inner) => {
                self.param_class_in_ancestry(inner, self_class)
            }
            RetainedParamType::Union(members) => members
                .iter()
                .all(|m| self.param_class_in_ancestry(m, self_class)),
            _ => false,
        }
    }

    /// Selector-local acceptance of `ov` against every concrete argument class.
    /// Returns `No` on any proven reject, `Maybe` when an engaged param shape
    /// (or engaged rest/trailing param) cannot be decided, else `Yes`.
    fn overload_acceptance(
        &self,
        ov: &OverloadSignature,
        arg_classes: &[&str],
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> SelectorAcceptance {
        if arg_classes.len() < ov.required_positionals.len() {
            return SelectorAcceptance::No;
        }
        let needed = arg_classes.len() - ov.required_positionals.len();
        let optional_taken = needed.min(ov.optional_positionals.len());
        let mut outcome = SelectorAcceptance::Yes;
        for (index, (param, arg)) in ov
            .required_positionals
            .iter()
            .chain(ov.optional_positionals.iter().take(optional_taken))
            .zip(arg_classes.iter())
            .enumerate()
        {
            let shape = arg_shapes.and_then(|shapes| shapes.get(index));
            match self.param_selector_acceptance(param, arg, shape) {
                SelectorAcceptance::No => return SelectorAcceptance::No,
                SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                SelectorAcceptance::Yes => {}
            }
        }
        let rest_engaged =
            ov.has_rest_positionals && needed > ov.optional_positionals.len();
        if (rest_engaged || ov.has_trailing_positionals)
            && outcome == SelectorAcceptance::Yes
        {
            outcome = SelectorAcceptance::Maybe;
        }
        outcome
    }

    /// One parameter's selector-local acceptance (rigor-rs#1352). This is NOT
    /// [`Self::param_accepts_arg_class`] (which must stay accept-by-default for
    /// its other consumers): shapes the reference can refute (`nil`, literals,
    /// `bool`, `T?`, tuples) are rejected or kept undecidable so they never
    /// prove a wrong overload pick. When the call site knows the argument's
    /// generic type arguments (`arg_shape`), a parameter carrying type
    /// arguments is checked against them; a raw or unknown argument stays
    /// `Maybe` (rigor-rs#1361).
    fn param_selector_acceptance(
        &self,
        param: &RetainedParamType,
        arg_class: &str,
        arg_shape: Option<&RbsConstantShape>,
    ) -> SelectorAcceptance {
        let arg = arg_class.strip_prefix("::").unwrap_or(arg_class);
        match param {
            RetainedParamType::ClassInstance(name, type_args) => {
                self.class_instance_acceptance(name, type_args, arg_class, arg_shape)
            }
            RetainedParamType::Alias(_, _) | RetainedParamType::Interface(_, _) => {
                if self.param_accepts_arg_class(param, arg_class) {
                    SelectorAcceptance::Yes
                } else {
                    SelectorAcceptance::No
                }
            }
            RetainedParamType::Union(members) => {
                let mut maybe = false;
                for member in members {
                    match self.param_selector_acceptance(member, arg_class, arg_shape) {
                        SelectorAcceptance::Yes => return SelectorAcceptance::Yes,
                        SelectorAcceptance::Maybe => maybe = true,
                        SelectorAcceptance::No => {}
                    }
                }
                if maybe {
                    SelectorAcceptance::Maybe
                } else {
                    SelectorAcceptance::No
                }
            }
            RetainedParamType::Optional(inner) => {
                if arg == "NilClass" {
                    SelectorAcceptance::Yes
                } else {
                    self.param_selector_acceptance(inner, arg_class, arg_shape)
                }
            }
            RetainedParamType::Tuple(formal_elems) => match arg_shape {
                Some(RbsConstantShape::Tuple(actual_elems)) => {
                    if formal_elems.len() != actual_elems.len() {
                        return SelectorAcceptance::No;
                    }
                    let mut outcome = SelectorAcceptance::Yes;
                    for (formal, actual) in formal_elems.iter().zip(actual_elems) {
                        match self.type_arg_acceptance(formal, actual) {
                            SelectorAcceptance::No => return SelectorAcceptance::No,
                            SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                            SelectorAcceptance::Yes => {}
                        }
                    }
                    outcome
                }
                _ if arg == "Array" => SelectorAcceptance::Maybe,
                _ => SelectorAcceptance::No,
            },
            RetainedParamType::Intersection(_) | RetainedParamType::Variable(_) => {
                SelectorAcceptance::Maybe
            }
            RetainedParamType::Literal(scalar) => match scalar {
                rigor_types::Scalar::Nil => {
                    if arg == "NilClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                rigor_types::Scalar::Bool(true) => {
                    if arg == "TrueClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                rigor_types::Scalar::Bool(false) => {
                    if arg == "FalseClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                _ => SelectorAcceptance::Maybe,
            },
            RetainedParamType::Bool => {
                if matches!(arg, "TrueClass" | "FalseClass") {
                    SelectorAcceptance::Yes
                } else {
                    SelectorAcceptance::No
                }
            }
            RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_) => SelectorAcceptance::Maybe,
            RetainedParamType::Other(written) => match written.trim() {
                "untyped" => SelectorAcceptance::Yes,
                "nil" => {
                    if arg == "NilClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                "true" => {
                    if arg == "TrueClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                "false" => {
                    if arg == "FalseClass" {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                "bool" => {
                    if matches!(arg, "TrueClass" | "FalseClass") {
                        SelectorAcceptance::Yes
                    } else {
                        SelectorAcceptance::No
                    }
                }
                _ => SelectorAcceptance::Maybe,
            },
        }
    }

    fn class_instance_acceptance(
        &self,
        name: &str,
        type_args: &[RetainedParamType],
        arg_class: &str,
        arg_shape: Option<&RbsConstantShape>,
    ) -> SelectorAcceptance {
        match self.param_accepts_ordering(arg_class, name) {
            ClassOrdering::Equal | ClassOrdering::Subclass if type_args.is_empty() => {
                SelectorAcceptance::Yes
            }
            ClassOrdering::Equal | ClassOrdering::Subclass => {
                self.class_instance_type_args_acceptance(name, type_args, arg_shape)
            }
            ClassOrdering::Disjoint | ClassOrdering::Superclass => {
                if host_resolvable_class(arg_class) {
                    SelectorAcceptance::No
                } else {
                    SelectorAcceptance::Maybe
                }
            }
            ClassOrdering::Unknown => SelectorAcceptance::Maybe,
        }
    }

    /// The reference `accepts_nominal_args` / `accepts_range_constant_type_arg`
    /// over an argument whose type shape the call site knows (rigor-rs#1361).
    /// A raw or unknown argument is `Maybe`; a literal Range's endpoints are
    /// checked against a single formal type argument, matching the reference.
    fn class_instance_type_args_acceptance(
        &self,
        name: &str,
        type_args: &[RetainedParamType],
        arg_shape: Option<&RbsConstantShape>,
    ) -> SelectorAcceptance {
        let Some(shape) = arg_shape else {
            return SelectorAcceptance::Maybe;
        };
        match shape {
            RbsConstantShape::Literal(rigor_types::Scalar::Range(range)) => {
                if type_args.len() != 1 {
                    return SelectorAcceptance::Yes;
                }
                let endpoints: Vec<&rigor_types::Scalar> =
                    [range.begin(), range.end()].into_iter().flatten().collect();
                if endpoints.is_empty() {
                    return SelectorAcceptance::Yes;
                }
                let mut outcome = SelectorAcceptance::Yes;
                for endpoint in endpoints {
                    let endpoint_shape = RbsConstantShape::Literal(endpoint.clone());
                    match self.type_arg_acceptance(&type_args[0], &endpoint_shape) {
                        SelectorAcceptance::No => return SelectorAcceptance::No,
                        SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                        SelectorAcceptance::Yes => {}
                    }
                }
                outcome
            }
            RbsConstantShape::Literal(_) | RbsConstantShape::Nil | RbsConstantShape::Bool => {
                // The reference ignores type arguments for a Constant argument
                // except the Range endpoint check above.
                SelectorAcceptance::Yes
            }
            RbsConstantShape::ClassInstance(actual_name, actual_args) => {
                let param_class = name.strip_prefix("::").unwrap_or(name);
                let actual_name = actual_name.strip_prefix("::").unwrap_or(actual_name);
                let projected: Vec<RbsConstantShape> =
                    if type_args.len() == actual_args.len() {
                        actual_args.clone()
                    } else if !type_args.is_empty() && !actual_args.is_empty() {
                        if param_class == "Enumerable"
                            && type_args.len() == 1
                            && actual_name == "Hash"
                            && actual_args.len() == 2
                        {
                            vec![RbsConstantShape::Tuple(actual_args.clone())]
                        } else if param_class == "Enumerator"
                            && type_args.len() == 2
                            && actual_name == "Enumerator::ArithmeticSequence"
                            && actual_args.len() == 1
                        {
                            vec![actual_args[0].clone(), RbsConstantShape::Top]
                        } else {
                            return SelectorAcceptance::No;
                        }
                    } else {
                        actual_args.clone()
                    };
                if projected.is_empty() || projected.len() != type_args.len() {
                    return if projected.is_empty() {
                        SelectorAcceptance::Maybe
                    } else {
                        SelectorAcceptance::No
                    };
                }
                let mut outcome = SelectorAcceptance::Yes;
                for (formal, actual) in type_args.iter().zip(projected.iter()) {
                    match self.type_arg_acceptance(formal, actual) {
                        SelectorAcceptance::No => return SelectorAcceptance::No,
                        SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                        SelectorAcceptance::Yes => {}
                    }
                }
                outcome
            }
            RbsConstantShape::Tuple(actual_elems) => {
                let projected = if actual_elems.is_empty() {
                    RbsConstantShape::ClassInstance("Array", Vec::new())
                } else {
                    RbsConstantShape::ClassInstance(
                        "Array",
                        vec![RbsConstantShape::union_of(actual_elems.iter().cloned())],
                    )
                };
                self.class_instance_acceptance(name, type_args, "Array", Some(&projected))
            }
            RbsConstantShape::Union(members) => {
                let mut outcome = SelectorAcceptance::Yes;
                for member in members {
                    match self.class_instance_type_args_acceptance(name, type_args, Some(member))
                    {
                        SelectorAcceptance::No => return SelectorAcceptance::No,
                        SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                        SelectorAcceptance::Yes => {}
                    }
                }
                outcome
            }
            _ => SelectorAcceptance::Maybe,
        }
    }

    /// The reference `Type#accepts` for one actual type-argument shape against
    /// one retained formal parameter type (rigor-rs#1361).
    fn type_arg_acceptance(
        &self,
        formal: &RetainedParamType,
        actual: &RbsConstantShape,
    ) -> SelectorAcceptance {
        if let RetainedParamType::Other(written) = formal {
            if matches!(written.trim(), "untyped" | "top" | "void") {
                return SelectorAcceptance::Yes;
            }
        }
        match actual {
            RbsConstantShape::Bot => SelectorAcceptance::Yes,
            RbsConstantShape::Union(members) => {
                let mut outcome = SelectorAcceptance::Yes;
                for member in members {
                    match self.type_arg_acceptance(formal, member) {
                        SelectorAcceptance::No => return SelectorAcceptance::No,
                        SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                        SelectorAcceptance::Yes => {}
                    }
                }
                outcome
            }
            RbsConstantShape::Optional(inner) => {
                let nil = RbsConstantShape::Literal(rigor_types::Scalar::Nil);
                let inner_result = self.type_arg_acceptance(formal, inner);
                let nil_result = self.type_arg_acceptance(formal, &nil);
                match (inner_result, nil_result) {
                    (SelectorAcceptance::No, _) | (_, SelectorAcceptance::No) => {
                        SelectorAcceptance::No
                    }
                    (SelectorAcceptance::Maybe, _) | (_, SelectorAcceptance::Maybe) => {
                        SelectorAcceptance::Maybe
                    }
                    _ => SelectorAcceptance::Yes,
                }
            }
            RbsConstantShape::Intersection(members) => {
                let mut maybe = false;
                for member in members {
                    match self.type_arg_acceptance(formal, member) {
                        SelectorAcceptance::Yes => return SelectorAcceptance::Yes,
                        SelectorAcceptance::Maybe => maybe = true,
                        SelectorAcceptance::No => {}
                    }
                }
                if maybe {
                    SelectorAcceptance::Maybe
                } else {
                    SelectorAcceptance::No
                }
            }
            RbsConstantShape::Bool => {
                let t = RbsConstantShape::Literal(rigor_types::Scalar::Bool(true));
                let f = RbsConstantShape::Literal(rigor_types::Scalar::Bool(false));
                let tr = self.type_arg_acceptance(formal, &t);
                let fr = self.type_arg_acceptance(formal, &f);
                match (tr, fr) {
                    (SelectorAcceptance::No, _) | (_, SelectorAcceptance::No) => {
                        SelectorAcceptance::No
                    }
                    (SelectorAcceptance::Maybe, _) | (_, SelectorAcceptance::Maybe) => {
                        SelectorAcceptance::Maybe
                    }
                    _ => SelectorAcceptance::Yes,
                }
            }
            RbsConstantShape::Literal(scalar) => {
                self.param_selector_acceptance(
                    formal,
                    crate::scalar_class(scalar),
                    Some(actual),
                )
            }
            RbsConstantShape::Nil => {
                self.param_selector_acceptance(formal, "NilClass", Some(actual))
            }
            RbsConstantShape::ClassInstance(name, _) => {
                self.param_selector_acceptance(formal, name, Some(actual))
            }
            RbsConstantShape::Tuple(actual_elems) => {
                if let RetainedParamType::Tuple(formal_elems) = formal {
                    if formal_elems.len() != actual_elems.len() {
                        return SelectorAcceptance::No;
                    }
                    let mut outcome = SelectorAcceptance::Yes;
                    for (formal, actual) in formal_elems.iter().zip(actual_elems) {
                        match self.type_arg_acceptance(formal, actual) {
                            SelectorAcceptance::No => return SelectorAcceptance::No,
                            SelectorAcceptance::Maybe => outcome = SelectorAcceptance::Maybe,
                            SelectorAcceptance::Yes => {}
                        }
                    }
                    return outcome;
                }
                let projected = if actual_elems.is_empty() {
                    RbsConstantShape::ClassInstance("Array", Vec::new())
                } else {
                    RbsConstantShape::ClassInstance(
                        "Array",
                        vec![RbsConstantShape::union_of(actual_elems.iter().cloned())],
                    )
                };
                self.type_arg_acceptance(formal, &projected)
            }
            RbsConstantShape::ClassSingleton(_) => {
                self.param_selector_acceptance(formal, "Class", None)
            }
            RbsConstantShape::Proc => {
                self.param_selector_acceptance(formal, "Proc", None)
            }
            RbsConstantShape::Top
            | RbsConstantShape::Alias(_, _)
            | RbsConstantShape::Variable(_)
            | RbsConstantShape::SelfType
            | RbsConstantShape::InstanceType
            | RbsConstantShape::Record(_)
            | RbsConstantShape::Unknown => SelectorAcceptance::Maybe,
        }
    }

    /// The truthiness of one retained RBS return shape: `Some(true)` always
    /// truthy, `Some(false)` always falsey, `None` unknown (rigor-rs#1258).
    fn shape_evidence(
        &self,
        shape: &RbsConstantShape,
        type_vars: &[(&'static str, RbsConstantShape)],
    ) -> RbsEvidence {
        self.shape_evidence_depth(shape, 0, type_vars)
    }

    /// One unified walk over an RBS return shape, mirroring the reference
    /// translator's static-evidence outcome (`RbsTypeTranslator.translate_in`).
    /// This replaces the paired evidence/truthiness walks of #1312: the two
    /// must agree on which member an intersection picks, and only `Top` (not
    /// `Dynamic`/`untyped`) absorbs a union (rigor-rs#1343). Type variables
    /// resolve through `type_vars` before the walk (rigor-rs#1351).
    fn shape_evidence_depth(
        &self,
        shape: &RbsConstantShape,
        depth: usize,
        type_vars: &[(&'static str, RbsConstantShape)],
    ) -> RbsEvidence {
        match shape {
            RbsConstantShape::ClassInstance(name, _) => {
                // rigor-rs#1378: a failed definition still has a static
                // truthiness on the reference; only a dispatch on a failed
                // CLASS member reads `Dynamic[top]` (a failed module answers
                // through its `Object` fallback).
                let truth = Some(!matches!(
                    name.strip_prefix("::").unwrap_or(name),
                    "NilClass" | "FalseClass"
                ));
                if self.instance_receiver_failed(name) && !self.receiver_is_module(name) {
                    RbsEvidence::StaticFailedClass(truth)
                } else {
                    RbsEvidence::Static(truth)
                }
            }
            RbsConstantShape::ClassSingleton(_)
            | RbsConstantShape::Proc
            | RbsConstantShape::Tuple(_)
            | RbsConstantShape::Record(_)
            | RbsConstantShape::SelfType
            | RbsConstantShape::InstanceType => RbsEvidence::Static(Some(true)),
            RbsConstantShape::Literal(scalar) => RbsEvidence::Static(Some(!matches!(
                scalar,
                rigor_types::Scalar::Nil | rigor_types::Scalar::Bool(false)
            ))),
            RbsConstantShape::Nil => RbsEvidence::Static(Some(false)),
            // `translate_bool` folds `bool` to `true | false`: static evidence
            // whose truthiness is unknown.
            RbsConstantShape::Bool => RbsEvidence::Static(None),
            // `translate_optional` is `union(inner, Constant[nil])`.
            RbsConstantShape::Optional(inner) => RbsEvidence::union_of([
                self.shape_evidence_depth(inner, depth, type_vars),
                RbsEvidence::Static(Some(false)),
            ]),
            RbsConstantShape::Union(members) => RbsEvidence::union_of(
                members
                    .iter()
                    .map(|m| self.shape_evidence_depth(m, depth, type_vars)),
            ),
            RbsConstantShape::Intersection(members) => RbsEvidence::intersection_of(
                members
                    .iter()
                    .map(|m| self.shape_evidence_depth(m, depth, type_vars)),
            ),
            RbsConstantShape::Alias(name, args) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return RbsEvidence::Untyped;
                }
                let args: Vec<RetainedParamType> =
                    args.iter().map(shape_to_retained).collect();
                match self.expand_retained_alias(name, &args) {
                    Some(rhs) => {
                        self.retained_evidence_depth(&rhs, depth + 1, type_vars)
                    }
                    None => RbsEvidence::Untyped,
                }
            }
            RbsConstantShape::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.shape_evidence_depth(bound, depth + 1, type_vars)
                })
                .unwrap_or(RbsEvidence::Untyped),
            RbsConstantShape::Top => RbsEvidence::Top,
            RbsConstantShape::Bot => RbsEvidence::Bot,
            RbsConstantShape::Unknown => RbsEvidence::Untyped,
        }
    }

    /// The retained-`RetainedParamType` twin of [`Self::shape_evidence_depth`]
    /// (alias RHS, method-parameter aliases).
    fn retained_evidence_depth(
        &self,
        t: &RetainedParamType,
        depth: usize,
        type_vars: &[(&'static str, RbsConstantShape)],
    ) -> RbsEvidence {
        match t {
            RetainedParamType::ClassInstance(name, _) => {
                let truth = Some(!matches!(
                    name.strip_prefix("::").unwrap_or(name),
                    "NilClass" | "FalseClass"
                ));
                if self.instance_receiver_failed(name) && !self.receiver_is_module(name) {
                    RbsEvidence::StaticFailedClass(truth)
                } else {
                    RbsEvidence::Static(truth)
                }
            }
            RetainedParamType::Alias(name, args) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return RbsEvidence::Untyped;
                }
                match self.expand_retained_alias(name, args) {
                    Some(rhs) => {
                        self.retained_evidence_depth(&rhs, depth + 1, type_vars)
                    }
                    None => RbsEvidence::Untyped,
                }
            }
            RetainedParamType::Interface(_, _) => RbsEvidence::Untyped,
            RetainedParamType::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.shape_evidence_depth(bound, depth + 1, type_vars)
                })
                .unwrap_or(RbsEvidence::Untyped),
            RetainedParamType::Union(members) => RbsEvidence::union_of(
                members
                    .iter()
                    .map(|m| self.retained_evidence_depth(m, depth, type_vars)),
            ),
            RetainedParamType::Optional(inner) => RbsEvidence::union_of([
                self.retained_evidence_depth(inner, depth, type_vars),
                RbsEvidence::Static(Some(false)),
            ]),
            RetainedParamType::Intersection(members) => RbsEvidence::intersection_of(
                members
                    .iter()
                    .map(|m| self.retained_evidence_depth(m, depth, type_vars)),
            ),
            RetainedParamType::Tuple(_) => RbsEvidence::Static(Some(true)),
            RetainedParamType::Bool => RbsEvidence::Static(None),
            RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_) => RbsEvidence::Static(Some(true)),
            RetainedParamType::Literal(scalar) => RbsEvidence::Static(Some(!matches!(
                scalar,
                rigor_types::Scalar::Nil | rigor_types::Scalar::Bool(false)
            ))),
            RetainedParamType::Other(text) => Self::other_written_evidence(text),
        }
    }

    /// The exact-carrier twin of [`Self::shape_evidence_depth`], mirroring
    /// `RbsTypeTranslator.translate_in` for the shapes [`RbsConcreteReturn`]
    /// can name. Aliases expand, intersections pick their first non-`Top`
    /// non-`Dynamic` member, and unions drop `Bot`/absorb `Top`.
    fn shape_concrete_depth(
        &self,
        shape: &RbsConstantShape,
        depth: usize,
        type_vars: &[(&'static str, RbsConstantShape)],
    ) -> RbsConcreteShape {
        match shape {
            RbsConstantShape::ClassInstance(name, _) => {
                // `retained_const_type` already resolved the name lexically
                // (an absolute `::Name` keeps its root spelling). Re-running
                // the member resolver here would re-resolve a root `String`
                // against the enclosing namespace (`App::String`, #1253).
                if !self.qualified.contains_key(name) && !self.classes.contains_key(name) {
                    RbsConcreteShape::Unsupported
                } else {
                    RbsConcreteShape::Concrete(RbsConcreteReturn::Class(name))
                }
            }
            RbsConstantShape::Literal(scalar) => {
                RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(scalar.clone()))
            }
            RbsConstantShape::Bool => {
                RbsConcreteShape::Concrete(RbsConcreteReturn::Bool)
            }
            RbsConstantShape::Nil => RbsConcreteShape::Concrete(
                RbsConcreteReturn::Literal(rigor_types::Scalar::Nil),
            ),
            RbsConstantShape::ClassSingleton(_)
            | RbsConstantShape::Proc
            | RbsConstantShape::Tuple(_)
            | RbsConstantShape::Record(_)
            | RbsConstantShape::SelfType
            | RbsConstantShape::InstanceType => RbsConcreteShape::Unsupported,
            RbsConstantShape::Optional(inner) => RbsConcreteShape::union_of([
                self.shape_concrete_depth(inner, depth, type_vars),
                RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(
                    rigor_types::Scalar::Nil,
                )),
            ]),
            RbsConstantShape::Union(members) => RbsConcreteShape::union_of(
                members
                    .iter()
                    .map(|m| self.shape_concrete_depth(m, depth, type_vars)),
            ),
            RbsConstantShape::Intersection(members) => RbsConcreteShape::intersection_of(
                members
                    .iter()
                    .map(|m| self.shape_concrete_depth(m, depth, type_vars)),
            ),
            RbsConstantShape::Alias(name, args) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return RbsConcreteShape::Dynamic;
                }
                let args: Vec<RetainedParamType> =
                    args.iter().map(shape_to_retained).collect();
                match self.expand_retained_alias(name, &args) {
                    Some(rhs) => {
                        self.retained_concrete_depth(&rhs, depth + 1, type_vars)
                    }
                    None => RbsConcreteShape::Dynamic,
                }
            }
            RbsConstantShape::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.shape_concrete_depth(bound, depth + 1, type_vars)
                })
                .unwrap_or(RbsConcreteShape::Dynamic),
            RbsConstantShape::Top => RbsConcreteShape::Top,
            RbsConstantShape::Bot => RbsConcreteShape::Bot,
            RbsConstantShape::Unknown => RbsConcreteShape::Dynamic,
        }
    }

    fn retained_concrete_depth(
        &self,
        t: &RetainedParamType,
        depth: usize,
        type_vars: &[(&'static str, RbsConstantShape)],
    ) -> RbsConcreteShape {
        match t {
            RetainedParamType::ClassInstance(name, _) => {
                if !self.qualified.contains_key(name) && !self.classes.contains_key(name) {
                    RbsConcreteShape::Unsupported
                } else {
                    RbsConcreteShape::Concrete(RbsConcreteReturn::Class(name))
                }
            }
            RetainedParamType::Alias(name, args) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return RbsConcreteShape::Dynamic;
                }
                match self.expand_retained_alias(name, args) {
                    Some(rhs) => {
                        self.retained_concrete_depth(&rhs, depth + 1, type_vars)
                    }
                    None => RbsConcreteShape::Dynamic,
                }
            }
            RetainedParamType::Interface(_, _) => RbsConcreteShape::Dynamic,
            RetainedParamType::Variable(name) => type_vars
                .iter()
                .find(|(n, _)| *n == *name)
                .map(|(_, bound)| {
                    self.shape_concrete_depth(bound, depth + 1, type_vars)
                })
                .unwrap_or(RbsConcreteShape::Dynamic),
            RetainedParamType::Union(members) => RbsConcreteShape::union_of(
                members
                    .iter()
                    .map(|m| self.retained_concrete_depth(m, depth, type_vars)),
            ),
            RetainedParamType::Optional(inner) => RbsConcreteShape::union_of([
                self.retained_concrete_depth(inner, depth, type_vars),
                RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(
                    rigor_types::Scalar::Nil,
                )),
            ]),
            RetainedParamType::Intersection(members) => {
                RbsConcreteShape::intersection_of(
                    members
                        .iter()
                        .map(|m| self.retained_concrete_depth(m, depth, type_vars)),
                )
            }
            RetainedParamType::Tuple(_) => RbsConcreteShape::Unsupported,
            RetainedParamType::Bool => {
                RbsConcreteShape::Concrete(RbsConcreteReturn::Bool)
            }
            RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_) => RbsConcreteShape::Unsupported,
            RetainedParamType::Literal(scalar) => {
                RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(scalar.clone()))
            }
            RetainedParamType::Other(text) => Self::other_written_concrete(text),
        }
    }

    fn other_written_concrete(text: &str) -> RbsConcreteShape {
        let s = text.trim();
        match s {
            "nil" => RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(
                rigor_types::Scalar::Nil,
            )),
            "false" => RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(
                rigor_types::Scalar::Bool(false),
            )),
            "true" => RbsConcreteShape::Concrete(RbsConcreteReturn::Literal(
                rigor_types::Scalar::Bool(true),
            )),
            "bool" => RbsConcreteShape::Concrete(RbsConcreteReturn::Bool),
            "top" | "void" => RbsConcreteShape::Top,
            "bot" => RbsConcreteShape::Bot,
            "untyped" | "class" => RbsConcreteShape::Dynamic,
            _ if s.starts_with('_') => RbsConcreteShape::Dynamic,
            _ => RbsConcreteShape::Unsupported,
        }
    }

    /// Resolve `name`'s alias RHS with `args` substituted for its declared type
    /// parameters (`type t[T] = T; t[String]` ⇒ `String`).
    fn expand_retained_alias(
        &self,
        name: &str,
        args: &[RetainedParamType],
    ) -> Option<RetainedParamType> {
        let rhs = self.resolve_type_alias(name)?.clone();
        let params = self.type_alias_params(name);
        Some(match params {
            Some(params) if !params.is_empty() && params.len() == args.len() => {
                let subst: Vec<(&'static str, RetainedParamType)> = params
                    .iter()
                    .zip(args.iter())
                    .map(|(p, a)| (*p, a.clone()))
                    .collect();
                rhs.substitute_vars(&subst)
            }
            _ => rhs,
        })
    }

    /// Static-evidence outcome of a verbatim RBS `Other` leaf (`top`, `bot`,
    /// `untyped`, `true`, `false`, `nil`, `bool`, `self`, `instance`, a
    /// literal, proc, record, singleton or interface name).
    fn other_written_evidence(text: &str) -> RbsEvidence {
        let s = text.trim();
        match s {
            "top" | "void" => RbsEvidence::Top,
            "untyped" | "class" => RbsEvidence::Untyped,
            "bot" => RbsEvidence::Bot,
            "nil" | "false" => RbsEvidence::Static(Some(false)),
            "true" | "self" | "instance" => RbsEvidence::Static(Some(true)),
            "bool" => RbsEvidence::Static(None),
            _ if s.starts_with('_') => RbsEvidence::Untyped,
            _ => {
                if s.starts_with('^')
                    || s.starts_with('{')
                    || s.starts_with("singleton(")
                    || s.starts_with('"')
                    || s.starts_with('\'')
                    || s.starts_with(':')
                    || s.starts_with('-')
                    || s.chars().next().is_some_and(|c| c.is_ascii_digit())
                {
                    RbsEvidence::Static(Some(true))
                } else {
                    RbsEvidence::Static(None)
                }
            }
        }
    }

    fn instance_overloads_with_definer(
        &self,
        receiver: &str,
        chain: &[&'static str],
        method: &str,
        qualified: bool,
    ) -> Option<(&'static str, Vec<OverloadSignature>, bool, bool)> {
        let table = if qualified {
            MethodTable::Qualified
        } else {
            MethodTable::Short
        };
        let target = self.resolve_method_on_chain(table, chain, method)?;
        // The ancestor chain is first-definer order, so an earlier include's
        // original hides a later `| ...` continuation, and a prepend sits
        // ahead of the class so `chain.first()` is not the queried receiver.
        // Merge when the hit itself is overloading-only, or when a project
        // member on the chain is (rigor-rs#1390). Core chains stay on the
        // single-layer slot.
        if qualified
            && (self.target_is_overloading_only_method(target)
                || self.project_overload_continuation(chain, method))
        {
            if let InstanceStateOutcome::Found(state) =
                self.resolve_instance_state(receiver, method)
            {
                return Some((target.owner, state.overloads, target.via_alias, true));
            }
        }
        let overloads = self.resolved_overloads(target)?.to_vec();
        Some((target.owner, overloads, target.via_alias, false))
    }

    /// Collection-shape stage 2b: the class an RBS TOP-LEVEL object constant is
    /// declared to hold (`"ENV"` ⇒ `"RBS::Unnamed::ENVClass"`), or `None`.
    /// See [`Self::object_constants`] for the recording discipline.
    pub fn object_constant_class(&self, name: &str) -> Option<&'static str> {
        self.object_constants.get(name).copied()
    }

    /// rigor-rs#878 review — constant decls whose declared type the reference
    /// reads from a HOST-RESOLVED `sig/`, not the vendored `stdlib/` copy:
    /// `RBS::EnvironmentLoader` consults a resolvable installed gem's `sig/`
    /// first (`libraries_without_shadowed_bigdecimal_math` documents the same
    /// asymmetry for `BigDecimal` method types). On host ruby 4.0.5 the gem
    /// `bigdecimal-4.x`'s `sig/` declares `ROUND_MODE: round_mode` — an ALIAS
    /// the reference's `translate_constant_decl` declines to fold — while the
    /// vendored `stdlib/bigdecimal/bigdecimal.rbs` says `ROUND_MODE: Integer`,
    /// which would emit `call.undefined-method` where the oracle is silent.
    /// A full vendored-vs-host env diff showed this is the only constant whose
    /// decl type differs, and the fp-audit host IS the divergent host, so the
    /// port declines these names (a permanent coverage-loss direction: a host
    /// without the gem's sig would read the vendored `Integer`).
    const HOST_GEM_SIG_CONSTANT_DECLINES: &[&str] = &["BigDecimal::ROUND_MODE"];

    /// rigor-rs#878 — `rbs_loader.constant_type`: the retained declared type of
    /// the RBS constant `name` (a QUALIFIED name with no `::` marker —
    /// `"ARGV"`, `"Float::NAN"`, `"RBS::Unnamed::ENVClass"`…), or `None`
    /// when no constant declaration covers it. Class objects are NOT answered
    /// here — the `Singleton` rung above it owns those, exactly as the
    /// reference's `constant_for_name` sits below `singleton_for_name`.
    pub fn constant_type(&self, name: &str) -> Option<&RbsConstantShape> {
        if Self::HOST_GEM_SIG_CONSTANT_DECLINES.contains(&name) {
            return None;
        }
        self.constant_types.get(name)
    }

    /// rigor-rs#878: every class name a retained constant-declared type can
    /// mint — the Pass-2d twin of [`Self::tuple_return_class_names`].
    /// Declaration-driven (whatever the loaded env declares), so no name is
    /// special-cased.
    pub fn constant_decl_class_names(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for shape in self.constant_types.values() {
            shape.collect_class_names(&mut out);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The return class of `class_name#method` **when called WITHOUT a block** —
    /// the block-free-overloads-only companion of [`Self::method_return`],
    /// answering only where the flat slot LOSES the return to a divergent block
    /// overload (`String#split: (…) -> Array[String] | (…) { … } -> self`).
    ///
    /// FIRST-DEFINER-WINS, strictly: the walk stops at the first ancestor whose
    /// `methods` table declares `method`, and answers from THAT entry's
    /// `block_free_returns` alone — an override with no divergent block overload
    /// therefore declines instead of inheriting a further ancestor's slot.
    /// Instance `alias`es are resolved in each declaring entry's own context
    /// (rigor-rs#1302).
    ///
    /// rigor-rs#1333: route through the qualified registry whenever a
    /// qualified entry exists, so a namespaced core twin cannot leak its
    /// block-free return into a core receiver.
    pub fn method_return_block_free(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<&'static str> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        if self.qualified.contains_key(class_name) {
            return self.qualified_method_return_block_free(class_name, method);
        }
        let (&key, _) = self.classes.get_key_value(class_name)?;
        if let Some(hit) = self
            .method_memo
            .lock()
            .unwrap()
            .get(&key)
            .and_then(|m| m.block_free.get(method))
        {
            return *hit;
        }
        let out = self
            .resolve_method_on_key(MethodTable::Short, key, method)
            .and_then(|t| self.resolved_block_free_return(t));
        self.method_memo
            .lock()
            .unwrap()
            .entry(key)
            .or_default()
            .block_free
            .insert(method.into(), out);
        out
    }

    /// The singleton twin of [`Self::method_return_block_free`] (`Dir.glob`,
    /// `Dir.[]`), walked over the own superclass chain like
    /// [`Self::singleton_method_return`]. Singleton aliases resolve through
    /// their target on the QUERIED class. rigor-rs#1333: route through the
    /// qualified registry whenever a qualified entry exists.
    pub fn singleton_method_return_block_free(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<&'static str> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        if self.qualified.contains_key(class_name) {
            return self.qualified_singleton_method_return_block_free(class_name, method, 0);
        }
        self.singleton_block_free_inner(class_name, method, 0)
    }

    fn singleton_block_free_inner(
        &self,
        class_name: &str,
        method: &str,
        depth: usize,
    ) -> Option<&'static str> {
        if depth >= 16 {
            return None;
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let (&key, entry) = self.classes.get_key_value(name)?;
            if !seen.insert(key) {
                return None; // superclass cycle guard.
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return None;
            }
            if entry.singleton_methods.contains_key(method) {
                return entry.singleton_block_free_returns.get(method).copied();
            }
            if let Some(&target) = entry.singleton_aliases.get(method) {
                return self.singleton_block_free_inner(class_name, target, depth + 1);
            }
            cur = entry.superclass;
        }
        None
    }

    // -- ADR-0042 Slice 5: qualified-key routing for the return-lookup family --
    //
    // The existence gates (`class_has_singleton_method`, `class_has_method`)
    // were routed through the qualified registry in Slices 2-3; the RETURN
    // lookups above still opened with the short-key `classes` map, so every
    // namespaced receiver (`Digest::SHA256`) missed to `None` ⇒ Dynamic and the
    // chained call went unwitnessed. Each public member of the family
    // (`method_return`, `method_tuple_return`, `method_return_nilable`,
    // `method_return_with_block`, `method_return_block_free`,
    // `method_return_is_void`, `singleton_method_return`,
    // `singleton_method_tuple_return`, `singleton_method_return_block_free`,
    // `singleton_method_is_void`) routes a name PRESENT in the qualified
    // registry to the twins below (rigor-rs#1333). A top-level core name now
    // takes the qualified branch too: the short map merges every same-leaf
    // declaration, so a namespaced twin (`App::Kernel`, `App::Object`, …) must
    // not leak into core receivers. The short path remains only for a short
    // key with no qualified twin.
    //
    // Name resolution is the FP boundary of this slice and is two-tiered:
    //
    // * A FULL-FIDELITY reference (`superclass_written` / `includes_written`:
    //   the written path + absolute bit + its recorded lexical context)
    //   resolves by RBS's own deterministic rule — innermost context scope
    //   outward, then root — via [`Self::resolve_written_ref`]. No information
    //   was lost, so the first hit IS the reference's answer, not a guess.
    // * A LEAF-ONLY reference (the flat return slots, whose namespace and
    //   absolute bit `method_signature` discarded) resolves via
    //   [`Self::resolve_member_type_ref`]: every scope on the walk that holds
    //   the leaf is a candidate, and anything other than EXACTLY ONE candidate
    //   (unanimous across all recorded member contexts) DECLINES — the leaf
    //   `Class` (∈ {`::Class`, `Digest::Class`}) and leaf `Base`
    //   (∈ {`Random::Base`, `Digest::Base`}) shapes must never resolve by
    //   guess. Declining loses coverage; guessing manufactures FPs.

    /// `TypeNameResolver#resolve_namespace0` for a WRITTEN
    /// (namespace-preserving) type reference against `ctx` (innermost scope
    /// LAST): an absolute `"::X::Y"` looks up its exact key; a relative name
    /// binds its HEAD segment at the first lexical scope — innermost-outward,
    /// then root — holding `scope::head`, then requires each tail segment
    /// under the bound namespace. `None` when nothing binds
    /// (`resolve_namespace0`'s `nil` — the name stays written-relative and
    /// `absolute!` later reads it as `::`-rooted, so the root `written`
    /// lookup is the correct fallback there) — a conservative decline.
    ///
    /// When the binding scope holds `scope::head` (or `cur::seg`) as a KNOWN
    /// non-class/module name — a class/module alias (`aliased_name?` binds,
    /// and the reference then normalizes through the alias target the port
    /// does not record), interface or type alias (`has_type_name?` binds
    /// them too) — the reference resolves through it and this walk cannot
    /// follow. Returning an outer/root namesake instead would mint a type
    /// the reference never produced — a false positive — so those decline
    /// as well (issue #168 review).
    fn resolve_written_ref(&self, written: &str, ctx: &[&'static str]) -> Option<&'static str> {
        if let Some(abs) = written.strip_prefix("::") {
            return self.qualified.get_key_value(abs).map(|(&k, _)| k);
        }
        let mut segs = written.split("::");
        let head = segs.next()?;
        let root_fallback = || self.qualified.get_key_value(written).map(|(&k, _)| k);
        let head_hit = ctx
            .iter()
            .rev()
            .map(|scope| format!("{scope}::{head}"))
            .chain(std::iter::once(head.to_string()))
            .find_map(|cand| {
                if let Some((&k, _)) = self.qualified.get_key_value(cand.as_str()) {
                    Some(Ok(k))
                } else if self.type_names.contains(cand.as_str()) {
                    Some(Err(()))
                } else {
                    None
                }
            });
        let mut cur = match head_hit {
            Some(Ok(k)) => k,
            Some(Err(())) => return None,
            None => return root_fallback(),
        };
        for seg in segs {
            let cand = format!("{cur}::{seg}");
            if let Some((&k, _)) = self.qualified.get_key_value(cand.as_str()) {
                cur = k;
            } else if self.type_names.contains(cand.as_str()) {
                return None;
            } else {
                return root_fallback();
            }
        }
        Some(cur)
    }

    /// Resolve a type reference whose stored spelling the flat slots carried:
    /// a leading `"::"` (absolute / `use`-mapped / `resolve-type-names:
    /// false` root-only — issue #168) looks up its exact key; a leaf/written
    /// path resolves in ONE lexical context, every scope on the
    /// innermost-outward walk (plus the root) that holds the name a
    /// candidate, and the resolution succeeds ONLY when exactly one distinct
    /// candidate exists. Two or more ⇒ the discarded qualifier could have
    /// picked either ⇒ DECLINE (`None`) — never guess.
    fn resolve_leaf_unique(&self, leaf: &str, ctx: &[&'static str]) -> Option<&'static str> {
        if let Some(abs) = leaf.strip_prefix("::") {
            return self.qualified.get_key_value(abs).map(|(&k, _)| k);
        }
        let mut found: Option<&'static str> = None;
        for scope in ctx.iter().rev() {
            let cand = format!("{scope}::{leaf}");
            if let Some((&k, _)) = self.qualified.get_key_value(cand.as_str()) {
                match found {
                    Some(f) if f != k => return None,
                    _ => found = Some(k),
                }
            }
        }
        if let Some((&k, _)) = self.qualified.get_key_value(leaf) {
            match found {
                Some(f) if f != k => return None,
                _ => found = Some(k),
            }
        }
        found
    }

    /// Resolve a member-level type reference (a flat return-class name) of the
    /// entry `definer`, in EVERY member context the entry was ingested under,
    /// adopting only a unanimous answer. A definer with no recorded context
    /// (pre-Slice-5 stub data) or any disagreement declines.
    ///
    /// The per-context resolver is chosen by the STORED name's fidelity
    /// (issue #168):
    ///
    /// * A name a PROJECT signature stores is full-fidelity — `member_name`
    ///   under a `FileSigCtx` keeps the written namespace (`Ns::Impl`,
    ///   `Impl`, `::X`), so it resolves by RBS's own deterministic rule —
    ///   [`Self::resolve_written_ref`]: head segment innermost-outward,
    ///   FIRST hit binds (`Ns::Impl` shadows a root `Impl` written inside
    ///   `module Ns`), a bound head that fails its tail falls back to the
    ///   written path at root (the reference keeps the relative name, which
    ///   `validate_type_name`'s `absolute!` then reads as `::`-rooted).
    /// * A bundled entry's flat LEAF (`Instance`, namespace discarded by
    ///   `type_name_str` at ingest) keeps [`Self::resolve_leaf_unique`]'s
    ///   uniqueness requirement: there first-hit could mint a class the
    ///   discarded qualifier would not have resolved to.
    fn resolve_member_type_ref(&self, definer: &str, name: &str) -> Option<&'static str> {
        let entry = self.qualified.get(definer)?;
        let project = self.qualified_project_sig_classes.contains(definer);
        self.resolve_type_ref_in_ctxs(&entry.member_ctxs, project, name)
    }

    /// Resolve a member-level return-type spelling through a set of inner
    /// lexical contexts, adopting only a unanimous answer. Shared by class /
    /// module entries and flattened interface members (rigor-rs#1302).
    fn resolve_type_ref_in_ctxs(
        &self,
        ctxs: &[Vec<&'static str>],
        project: bool,
        name: &str,
    ) -> Option<&'static str> {
        let mut agreed: Option<&'static str> = None;
        for ctx in ctxs {
            let r = if project {
                self.resolve_written_ref(name, ctx)?
            } else {
                self.resolve_leaf_unique(name, ctx)?
            };
            match agreed {
                Some(prev) if prev != r => return None,
                _ => agreed = Some(r),
            }
        }
        agreed
    }

    /// The interface twin of [`Self::resolve_member_type_ref`]: a flattened
    /// interface member resolves its return spelling in the originating
    /// interface's member contexts (`owners`), not the including interface's.
    fn resolve_interface_member_type_ref(
        &self,
        iface_key: &'static str,
        method: &'static str,
        name: &str,
    ) -> Option<&'static str> {
        let members = self.interface_members.get(iface_key)?;
        let owner = members.owners.get(method).copied().unwrap_or(iface_key);
        let owner_members = self.interface_members.get(owner).unwrap_or(members);
        self.resolve_type_ref_in_ctxs(&owner_members.member_ctxs, owner_members.project, name)
    }

    /// Whether every `Class` name inside a tuple-return shape list resolves —
    /// unambiguously, unanimously — to ITSELF (the stored written name IS the
    /// qualified key RBS resolution arrives at from `definer`). Only then may
    /// the qualified path hand the stored shapes onward verbatim: the caller
    /// interns element nominals by the literal stored name, so a name that
    /// resolves elsewhere (or not at all) would mint the wrong class ⇒ decline
    /// the whole tuple. `Unknown` elements are fine (they intern to Dynamic).
    fn tuple_shapes_self_resolving(&self, definer: &str, shapes: &[RbsReturnShape]) -> bool {
        shapes.iter().all(|s| match s {
            RbsReturnShape::Class(name) => {
                self.resolve_member_type_ref(definer, name) == Some(name)
            }
            RbsReturnShape::Tuple(inner) => self.tuple_shapes_self_resolving(definer, inner),
            RbsReturnShape::Unknown => true,
        })
    }

    /// The implicit-`Object` superclass default for a QUALIFIED entry (the
    /// qualified map is not Object-defaulted in [`Builder::finish`]), mirroring
    /// [`Self::qualified_class_has_method`]: classes (not modules, not
    /// `BasicObject`) fall back to `Object`.
    fn qualified_default_superclass(&self, key: &'static str, entry: &ClassEntry) -> Option<&'static str> {
        if !entry.is_module && key != "BasicObject" {
            self.qualified.get_key_value("Object").map(|(&k, _)| k)
        } else {
            None
        }
    }

    /// The flattened INSTANCE ancestor chain of a qualified entry — the class
    /// itself, its includes, then its superclass's chain, in the SAME order as
    /// the short-key [`Self::ancestors`] — with every reference resolved
    /// through [`Self::resolve_written_ref`]. The walk STOPS at the first
    /// unresolvable reference or unbuildable entry: everything already pushed
    /// precedes the break in first-definer-wins order, so a hit on the prefix
    /// is genuinely the first definer, while a miss on a truncated chain is
    /// inconclusive (the caller's `None`/`false` fallthrough is the
    /// conservative answer either way).
    fn qualified_ancestors_prefix(&self, qname: &str) -> Vec<&'static str> {
        self.qualified_ancestors(qname).0
    }

    /// [`Self::qualified_ancestors_prefix`] plus the COMPLETENESS bit its
    /// callers discard: `false` when the walk stopped early (an unresolvable
    /// reference or an unbuildable entry), so the chain is a prefix and a MISS
    /// on it is inconclusive. S1's absence witness needs the bit.
    /// rigor-rs#288: the QUALIFIED ancestor chain of `qname` as
    /// [`Self::qualified_ancestors`] resolves it (each superclass / mixin
    /// reference resolved as written against its lexical context), PARTIAL
    /// when a link could not be resolved, empty when `qname` is not a
    /// qualified entry. For a may-answer reader only: a caller that asks
    /// "could some ancestor answer" gains names from this and can only
    /// decline more. The short-key [`Self::ancestor_names`] answers `None`
    /// for every namespaced name, so without this a `Digest::SHA256`
    /// receiver's walk never reached `Object` / `Kernel`.
    pub fn qualified_ancestor_names(&self, qname: &str) -> Vec<&'static str> {
        self.qualified_ancestors(qname).0
    }

    /// Whether `qname`'s qualified instance ancestor chain resolves completely
    /// (rigor-rs#1400): an unresolved superclass/mixin or unbuildable link
    /// makes the reference's `build_instance` raise, so dispatch on the class
    /// reads `Dynamic[top]`. Unknown names answer `false`; callers gate on
    /// `knows_qualified_class` first.
    pub fn qualified_chain_complete(&self, qname: &str) -> bool {
        self.qualified_ancestors(qname).1
    }

    fn qualified_ancestors(&self, qname: &str) -> (Vec<&'static str>, bool) {
        let Some((&start, _)) = self.qualified.get_key_value(qname) else {
            return (Vec::new(), false);
        };
        let mut walk = QualifiedWalk { ok: true, ..Default::default() };
        self.collect_qualified(start, &mut walk, true);
        (walk.order, walk.ok)
    }

    /// Whether the DECLARATION chain of `qname` resolves completely, ignoring
    /// `qname`'s own alias-only build failure. An `extend`ed module whose own
    /// alias failed still contributes its intact declarations to the extender
    /// (rigor-rs#1278), so its chain is complete when started below the root.
    fn qualified_declaration_chain_complete(&self, qname: &str) -> bool {
        let Some((&start, _)) = self.qualified.get_key_value(qname) else {
            return false;
        };
        let mut walk = QualifiedWalk { ok: true, ..Default::default() };
        self.collect_qualified(start, &mut walk, false);
        walk.ok
    }

    /// The class/module self-type targets `RBS::DefinitionBuilder::AncestorBuilder#instance_ancestors`
    /// recurses into for a MODULE entry: its declared non-interface self-types,
    /// or the implicit `Object` self-type when none is written. Interfaces are
    /// skipped (`mod.name.class?` is false there). A project-introduced module
    /// whose written self-type is not buildable (`NoSelfTypeFoundError` and
    /// kin) or does not resolve answers `None`, which every caller treats as an
    /// incomplete/failed build.
    fn qualified_self_type_links(
        &self,
        key: &'static str,
        entry: &ClassEntry,
    ) -> Option<Vec<&'static str>> {
        if !entry.is_module {
            return Some(Vec::new());
        }
        let project = self.qualified_project_sig_classes.contains(key);
        if project
            && entry
                .self_types_written
                .iter()
                .any(|(w, ctx)| !self.self_type_buildable(w, ctx))
        {
            return None;
        }
        if entry.self_types_written.is_empty() {
            let mut links = Vec::new();
            if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                links.push(object);
            }
            return Some(links);
        }
        let mut links = Vec::new();
        for (w, ctx) in &entry.self_types_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                continue;
            }
            match self.resolve_written_ref(w, ctx) {
                Some(target) if self.qualified.contains_key(target) => {
                    if !links.contains(&target) {
                        links.push(target);
                    }
                }
                _ if project => return None,
                _ => {}
            }
        }
        Some(links)
    }

    /// Whether the reference's `instance_ancestors(key)` completes without
    /// raising, used for a module's self-type target. Mirrors the reference's
    /// recursion order (superclass, self-types, includes, prepends), sharing
    /// `on_stack` with the enclosing `collect_qualified` walk so a back edge to
    /// the including class/module is the reference's `RecursiveAncestorError`.
    /// `main_seen` is the enclosing walk's completed set (the reference's
    /// `instance_ancestors_cache`); `checked` memoises this side walk's own
    /// successful targets without adding them to the method-resolution order.
    fn qualified_instance_ancestors_ok(
        &self,
        key: &'static str,
        at_start: bool,
        on_stack: &mut HashSet<&'static str>,
        checked: &mut HashSet<&'static str>,
        main_seen: &HashSet<&'static str>,
    ) -> bool {
        if on_stack.contains(key) {
            return false;
        }
        if main_seen.contains(key) || checked.contains(key) {
            return true;
        }
        let Some(entry) = self.qualified.get(key) else {
            return false;
        };
        if entry.instance_unbuildable && (!entry.instance_def_nil || at_start) {
            return false;
        }
        on_stack.insert(key);
        let mut ok = true;
        if !entry.is_module && key != "BasicObject" {
            match &entry.superclass_written {
                Some((w, ctx)) => match self.resolve_written_ref(w, ctx) {
                    Some(s) if self.qualified.get(s).is_some_and(|e| !e.is_module) => {
                        ok = self.qualified_instance_ancestors_ok(
                            s, false, on_stack, checked, main_seen,
                        );
                    }
                    _ => ok = false,
                },
                None => {
                    if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                        ok = self.qualified_instance_ancestors_ok(
                            object, false, on_stack, checked, main_seen,
                        );
                    }
                }
            }
        }
        if ok && entry.is_module {
            match self.qualified_self_type_links(key, entry) {
                Some(links) => {
                    for target in links {
                        if !self.qualified_instance_ancestors_ok(
                            target, true, on_stack, checked, main_seen,
                        ) {
                            ok = false;
                            break;
                        }
                    }
                }
                None => ok = false,
            }
        }
        if ok {
            for (w, ctx) in &entry.includes_written {
                match self.resolve_written_ref(w, ctx) {
                    Some(m) if self.qualified.get(m).is_some_and(|e| e.is_module) => {
                        if !self.qualified_instance_ancestors_ok(
                            m, false, on_stack, checked, main_seen,
                        ) {
                            ok = false;
                            break;
                        }
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if ok {
            for (w, ctx) in &entry.prepends_written {
                match self.resolve_written_ref(w, ctx) {
                    Some(m) if self.qualified.get(m).is_some_and(|e| e.is_module) => {
                        if !self.qualified_instance_ancestors_ok(
                            m, false, on_stack, checked, main_seen,
                        ) {
                            ok = false;
                            break;
                        }
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        on_stack.remove(key);
        if ok {
            checked.insert(key);
        }
        ok
    }

    /// `on_stack` holds the entries whose walk is still open: revisiting one
    /// is a BACK edge — a cyclic superclass or mixin chain (`class A < B` /
    /// `class B < A`, `M1 ⇄ M2`) — which the reference's ancestor builder
    /// rejects with `RBS::RecursiveAncestorError` (upstream v0.4.7 #2573:
    /// the class reads `Dynamic[top]`), so the chain is incomplete. A plain
    /// revisit (`seen`, not on the stack) is a diamond and stays legal. A
    /// module's class-like self-type is recursed the same way (including the
    /// implicit `Object` self-type), so a self-type cycle or an unbuildable
    /// self-type target also makes the chain incomplete.
    fn collect_qualified(
        &self,
        key: &'static str,
        walk: &mut QualifiedWalk,
        at_start: bool,
    ) {
        if !walk.ok {
            return;
        }
        if walk.on_stack.contains(key) {
            walk.ok = false;
            return;
        }
        let Some(entry) = self.qualified.get(key) else {
            walk.ok = false;
            return;
        };
        // An unbuildable instance definition has no known surface (its tables
        // were emptied); walking past it could skip the true first definer.
        // An unbuildable instance definition has no known surface (its tables
        // were emptied); walking past it could skip the true first definer —
        // EXCEPT a `def_nil` entry, whose nil def contributes empty surface
        // while the DESCENDANT's build succeeds (rigor-rs#493 item 12):
        // `qualified_ancestors("Integer")` walks through a nil `Kernel` so
        // `i.wut` still fires. At the walk's own START a `def_nil` entry is
        // still inconclusive — `qualified_ancestors("Hash")` must not stand
        // behind `h.zzz`.
        if entry.instance_unbuildable && (!entry.instance_def_nil || at_start) {
            walk.ok = false;
            return;
        }
        if !walk.seen.insert(key) {
            return;
        }
        walk.on_stack.insert(key);
        if entry.is_module {
            let mut self_ok = true;
            match self.qualified_self_type_links(key, entry) {
                Some(links) => {
                    for target in links {
                        if !self.qualified_instance_ancestors_ok(
                            target,
                            true,
                            &mut walk.on_stack,
                            &mut walk.checked,
                            &walk.seen,
                        ) {
                            self_ok = false;
                            break;
                        }
                    }
                }
                None => self_ok = false,
            }
            if !self_ok {
                walk.on_stack.remove(key);
                walk.ok = false;
                return;
            }
        }
        self.collect_qualified_edges(key, entry, walk);
        walk.on_stack.remove(key);
    }

    fn collect_qualified_edges(
        &self,
        key: &'static str,
        entry: &ClassEntry,
        walk: &mut QualifiedWalk,
    ) {
        // See `collect`: a PREPENDED module precedes the prepending class.
        for (w, ctx) in &entry.prepends_written {
            match self.resolve_written_ref(w, ctx) {
                Some(m) => {
                    if self.qualified.get(m).is_some_and(|e| !e.is_module) {
                        walk.ok = false;
                        return;
                    }
                    self.collect_qualified(m, walk, false);
                }
                None => {
                    walk.ok = false;
                    return;
                }
            }
            if !walk.ok {
                return;
            }
        }
        walk.order.push(key);
        for (w, ctx) in &entry.includes_written {
            // A valid interface `include _I` is part of the class/module
            // definition but is not a class/module ancestor link: skip it
            // without truncating the chain (rigor-rs#1302). An unresolved
            // `_`-leaf still fails the build like any missing mixin.
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if (leaf.starts_with('_') || self.interface_members.contains_key(leaf))
                && self
                    .resolve_interface_key(w, ctx)
                    .is_some_and(|k| self.interface_members.contains_key(k))
            {
                continue;
            }
            match self.resolve_written_ref(w, ctx) {
                Some(m) => {
                    if self.qualified.get(m).is_some_and(|e| !e.is_module) {
                        walk.ok = false;
                        return;
                    }
                    self.collect_qualified(m, walk, false);
                }
                None => {
                    walk.ok = false;
                    return;
                }
            }
            if !walk.ok {
                return;
            }
        }
        let sup = match &entry.superclass_written {
            Some((w, ctx)) => match self.resolve_written_ref(w, ctx) {
                Some(s) => Some(s),
                None => {
                    walk.ok = false;
                    return;
                }
            },
            None => self.qualified_default_superclass(key, entry),
        };
        if let Some(s) = sup {
            // The reference's `build_instance` raises when a superclass
            // resolves to a MODULE (`class D < Mod` is not a class) — the
            // whole definition collapses to `Dynamic[Top]` there. Issue #168
            // made this reachable: a synthesized `module` namespace stub can
            // sit where a project `< X` points.
            if self.qualified.get(s).is_some_and(|e| e.is_module) {
                walk.ok = false;
                return;
            }
            self.collect_qualified(s, walk, false);
        }
    }

    /// Collect the chronological singleton-definition layers of `qname` in
    /// RBS's `build_singleton0` / `define_instance` import order, plus a
    /// completeness bit. `false` means the reference's build raises somewhere
    /// (unresolved / non-module / unbuildable `extend`, bad type-argument
    /// count, a failing included/prepended module, a superclass cycle, an
    /// unbuildable entry): every lookup must decline rather than answer from a
    /// partial prefix.
    fn qualified_singleton_layers(&self, qname: &str) -> (Vec<SingletonLayer>, bool) {
        let Some((&start, _)) = self.qualified.get_key_value(qname) else {
            return (Vec::new(), false);
        };
        let mut layers = Vec::new();
        let mut seen = HashSet::new();
        let mut ok = true;
        self.push_singleton_class_layers(start, &mut layers, &mut seen, true, &mut ok);
        (layers, ok)
    }

    fn push_singleton_class_layers(
        &self,
        key: &'static str,
        layers: &mut Vec<SingletonLayer>,
        seen: &mut HashSet<&'static str>,
        at_start: bool,
        ok: &mut bool,
    ) {
        if !*ok {
            return;
        }
        let Some(entry) = self.qualified.get(key) else {
            *ok = false;
            return;
        };
        if entry.singleton_unbuildable && (!entry.singleton_def_nil || at_start) {
            *ok = false;
            return;
        }
        if !seen.insert(key) {
            *ok = false;
            return;
        }
        if !entry.is_module && key != "BasicObject" {
            let sup = match &entry.superclass_written {
                Some((w, ctx)) => match self.resolve_written_ref(w, ctx) {
                    Some(s) => Some(s),
                    None => {
                        *ok = false;
                        return;
                    }
                },
                None => self.qualified_default_superclass(key, entry),
            };
            if let Some(s) = sup {
                if self.qualified.get(s).is_some_and(|e| e.is_module) {
                    *ok = false;
                    return;
                }
                self.push_singleton_class_layers(s, layers, seen, false, ok);
                if !*ok {
                    return;
                }
            }
        }
        // `extend`ed modules, in written order: each define_instance import
        // overwrites the previous one, so the LAST `extend` wins.
        for (idx, (w, ctx)) in entry.extends_written.iter().enumerate() {
            let Some(m) = self.resolve_written_ref(w, ctx) else {
                *ok = false;
                return;
            };
            let Some(mentry) = self.qualified.get(m) else {
                *ok = false;
                return;
            };
            if !mentry.is_module {
                *ok = false;
                return;
            }
            let args = entry.extends_args.get(idx).cloned().unwrap_or_default();
            if !self.extend_type_args_valid(mentry, &args)
                || !self.qualified_define_instance_complete(m)
            {
                *ok = false;
                return;
            }
            let subst = Self::module_subst(mentry, &args);
            let mut stack = HashSet::new();
            self.push_define_instance_layers(m, &subst, layers, &mut stack, ok);
            if !*ok {
                return;
            }
        }
        layers.push(SingletonLayer {
            entry: key,
            kind: SingletonLayerKind::SingletonOwn,
            subst: Vec::new(),
        });
    }

    fn extend_type_args_valid(
        &self,
        entry: &ClassEntry,
        args: &[RetainedParamType],
    ) -> bool {
        if entry.decl_type_params.is_empty() {
            return true;
        }
        if entry.decl_type_params.len() > 1 {
            return false;
        }
        let max = entry.decl_type_params[0];
        let min = entry.type_param_required.unwrap_or(max).min(max);
        args.len() >= min && args.len() <= max
    }

    fn module_subst(
        entry: &ClassEntry,
        args: &[RetainedParamType],
    ) -> Vec<(&'static str, RetainedParamType)> {
        entry
            .type_param_names
            .iter()
            .copied()
            .zip(args.iter().cloned())
            .collect()
    }

    fn is_interface_include(&self, written: &str, ctx: &[&'static str]) -> bool {
        let leaf = written.rsplit("::").next().unwrap_or(written);
        matches!(
            self.resolve_interface_key(written, ctx),
            Some(k) if leaf.starts_with('_') || self.interface_members.contains_key(k)
        )
    }

    fn push_define_instance_layers(
        &self,
        key: &'static str,
        subst: &[(&'static str, RetainedParamType)],
        layers: &mut Vec<SingletonLayer>,
        stack: &mut HashSet<&'static str>,
        ok: &mut bool,
    ) {
        if !*ok {
            return;
        }
        let Some(entry) = self.qualified.get(key) else {
            *ok = false;
            return;
        };
        if entry.instance_unbuildable
            && !entry.instance_def_nil
            && !entry.instance_alias_only
        {
            *ok = false;
            return;
        }
        if !stack.insert(key) {
            *ok = false;
            return;
        }
        // Included modules in written order (later include wins).
        for (w, ctx) in &entry.includes_written {
            if self.is_interface_include(w, ctx) {
                continue;
            }
            let Some(m) = self.resolve_written_ref(w, ctx) else {
                stack.remove(key);
                *ok = false;
                return;
            };
            let Some(mentry) = self.qualified.get(m) else {
                stack.remove(key);
                *ok = false;
                return;
            };
            if !mentry.is_module || !self.qualified_define_instance_complete(m) {
                stack.remove(key);
                *ok = false;
                return;
            }
            self.push_define_instance_layers(m, &[], layers, stack, ok);
            if !*ok {
                stack.remove(key);
                return;
            }
        }
        // Included interfaces are imported in the same `import_methods` step,
        // ahead of the module's own members.
        let Some(ifaces) = self.direct_interface_keys(entry) else {
            stack.remove(key);
            *ok = false;
            return;
        };
        for iface in ifaces {
            if !self.interface_members.contains_key(iface) {
                stack.remove(key);
                *ok = false;
                return;
            }
            layers.push(SingletonLayer {
                entry: iface,
                kind: SingletonLayerKind::Interface,
                subst: Vec::new(),
            });
        }
        // The entry's own instance members (with its extension type args).
        layers.push(SingletonLayer {
            entry: key,
            kind: SingletonLayerKind::InstanceOwn,
            subst: subst.to_vec(),
        });
        // Prepended modules are imported after the own members (later prepend
        // wins; a prepended module sits ahead of the entry in RBS's MRO).
        for (w, ctx) in &entry.prepends_written {
            let Some(m) = self.resolve_written_ref(w, ctx) else {
                stack.remove(key);
                *ok = false;
                return;
            };
            let Some(mentry) = self.qualified.get(m) else {
                stack.remove(key);
                *ok = false;
                return;
            };
            if !mentry.is_module || !self.qualified_define_instance_complete(m) {
                stack.remove(key);
                *ok = false;
                return;
            }
            self.push_define_instance_layers(m, &[], layers, stack, ok);
            if !*ok {
                stack.remove(key);
                return;
            }
        }
        stack.remove(key);
    }

    fn qualified_instance_layers(&self, qname: &str) -> (Vec<SingletonLayer>, bool) {
        let Some((&start, _)) = self.qualified.get_key_value(qname) else {
            return (Vec::new(), false);
        };
        let mut layers = Vec::new();
        let mut stack = HashSet::new();
        let mut ok = true;
        self.push_instance_definition(start, &[], &mut layers, &mut stack, true, &mut ok);
        (layers, ok)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_instance_definition(
        &self,
        key: &'static str,
        subst: &[(&'static str, RetainedParamType)],
        layers: &mut Vec<SingletonLayer>,
        stack: &mut HashSet<&'static str>,
        at_start: bool,
        ok: &mut bool,
    ) {
        if !*ok {
            return;
        }
        let Some(entry) = self.qualified.get(key) else {
            *ok = false;
            return;
        };
        if entry.instance_unbuildable && (!entry.instance_def_nil || at_start) {
            *ok = false;
            return;
        }
        if !stack.insert(key) {
            *ok = false;
            return;
        }
        if !entry.is_module {
            let sup = match &entry.superclass_written {
                Some((w, ctx)) => match self.resolve_written_ref(w, ctx) {
                    Some(s) => Some(s),
                    None => {
                        stack.remove(key);
                        *ok = false;
                        return;
                    }
                },
                None => self.qualified_default_superclass(key, entry),
            };
            if let Some(s) = sup {
                if self.qualified.get(s).is_some_and(|e| e.is_module) {
                    stack.remove(key);
                    *ok = false;
                    return;
                }
                self.push_instance_definition(s, &[], layers, stack, false, ok);
                if !*ok {
                    stack.remove(key);
                    return;
                }
            }
        } else if entry.self_types_written.is_empty() {
            if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                self.push_instance_definition(object, &[], layers, stack, false, ok);
                if !*ok {
                    stack.remove(key);
                    return;
                }
            }
        } else {
            for (w, ctx) in &entry.self_types_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                if leaf.starts_with('_')
                    || self
                        .resolve_interface_key(w, ctx)
                        .is_some_and(|k| self.interface_members.contains_key(k))
                {
                    let Some(iface) = self.resolve_interface_key(w, ctx) else {
                        stack.remove(key);
                        *ok = false;
                        return;
                    };
                    if !self.interface_members.contains_key(iface) {
                        stack.remove(key);
                        *ok = false;
                        return;
                    }
                    layers.push(SingletonLayer {
                        entry: iface,
                        kind: SingletonLayerKind::Interface,
                        subst: Vec::new(),
                    });
                    continue;
                }
                let Some(target) = self.resolve_written_ref(w, ctx) else {
                    stack.remove(key);
                    *ok = false;
                    return;
                };
                if !self.qualified.contains_key(target) {
                    stack.remove(key);
                    *ok = false;
                    return;
                }
                self.push_instance_definition(target, &[], layers, stack, false, ok);
                if !*ok {
                    stack.remove(key);
                    return;
                }
            }
        }
        stack.remove(key);
        self.push_define_instance_layers(key, subst, layers, stack, ok);
    }

    fn resolve_instance_state_in_prefix(
        &self,
        layers: &[SingletonLayer],
        prefix_len: usize,
        method: &str,
        visits: &mut HashSet<(usize, &'static str)>,
    ) -> InstanceStateOutcome {
        for idx in (0..prefix_len).rev() {
            let layer = &layers[idx];
            if let Some(key) = self.layer_direct_method_key(layer, method) {
                let overloads = self.layer_direct_overloads(layer, key).unwrap_or_default();
                if self.layer_is_overloading_only(layer, key) {
                    let prev = self.resolve_instance_state_in_prefix(layers, idx, method, visits);
                    return match prev {
                        InstanceStateOutcome::Found(prev) => {
                            let mut merged = overloads;
                            merged.extend(prev.overloads);
                            InstanceStateOutcome::Found(InstanceMethodState {
                                overloads: merged,
                            })
                        }
                        InstanceStateOutcome::Absent
                        | InstanceStateOutcome::Invalid => InstanceStateOutcome::Invalid,
                    };
                }
                return InstanceStateOutcome::Found(InstanceMethodState { overloads });
            }
            if let Some((alias_key, old)) = self.layer_alias_target(layer, method) {
                return self.resolve_instance_alias_state(layers, idx, alias_key, old, visits);
            }
        }
        InstanceStateOutcome::Absent
    }

    fn resolve_instance_alias_state(
        &self,
        layers: &[SingletonLayer],
        idx: usize,
        alias_method: &'static str,
        old: &'static str,
        visits: &mut HashSet<(usize, &'static str)>,
    ) -> InstanceStateOutcome {
        if !visits.insert((idx, alias_method)) {
            return InstanceStateOutcome::Invalid;
        }
        let layer = &layers[idx];
        let out = (|| {
            if self.layer_direct_method_key(layer, old).is_some() {
                if old == alias_method {
                    return self.resolve_instance_state_in_prefix(layers, idx, old, visits);
                }
                return self.resolve_instance_state_in_prefix(layers, idx + 1, old, visits);
            }
            if old != alias_method {
                if let Some((next_key, next_old)) = self.layer_alias_target(layer, old) {
                    return self.resolve_instance_alias_state(
                        layers,
                        idx,
                        next_key,
                        next_old,
                        visits,
                    );
                }
            }
            match self.resolve_instance_state_in_prefix(layers, idx, old, visits) {
                InstanceStateOutcome::Found(state) => InstanceStateOutcome::Found(state),
                InstanceStateOutcome::Invalid => InstanceStateOutcome::Invalid,
                InstanceStateOutcome::Absent => {
                    if layer.kind == SingletonLayerKind::InstanceOwn {
                        if let Some(entry) = self.qualified.get(layer.entry) {
                            if let Some(found) = self.resolve_module_self_type_method(
                                MethodTable::Qualified,
                                layer.entry,
                                entry,
                                old,
                                &mut ResolveVisits::default(),
                            ) {
                                if let Some(raw) = self.resolved_overloads(found) {
                                    return InstanceStateOutcome::Found(InstanceMethodState {
                                        overloads: raw.to_vec(),
                                    });
                                }
                            }
                        }
                    }
                    InstanceStateOutcome::Absent
                }
            }
        })();
        visits.remove(&(idx, alias_method));
        out
    }

    fn resolve_instance_state(&self, qname: &str, method: &str) -> InstanceStateOutcome {
        let (layers, ok) = self.qualified_instance_layers(qname);
        if !ok || layers.is_empty() {
            return InstanceStateOutcome::Invalid;
        }
        let mut visits: HashSet<(usize, &'static str)> = HashSet::new();
        self.resolve_instance_state_in_prefix(&layers, layers.len(), method, &mut visits)
    }

    fn target_is_overloading_only_method(&self, target: ResolvedMethod) -> bool {
        match target.table {
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)
                .is_some_and(|e| e.is_overloading_only_method(target.method)),
            MethodTable::Short => self
                .classes
                .get(target.owner)
                .is_some_and(|e| e.is_overloading_only_method(target.method)),
            MethodTable::Interface => false,
        }
    }

    /// A project `| ...` member anywhere on `chain` continues an earlier
    /// original. The ancestor walk's first hit can be that original, which
    /// would hide the continuation (rigor-rs#1390). Core entries are excluded
    /// so a bundled overloading member cannot change a core receiver's slot.
    fn project_overload_continuation(&self, chain: &[&'static str], method: &str) -> bool {
        chain.iter().any(|&k| {
            self.qualified_project_sig_classes.contains(k)
                && self
                    .qualified
                    .get(k)
                    .is_some_and(|e| e.is_overloading_only_method(method))
        })
    }

    /// Whether `class_name`'s instance definition continues `method` with a
    /// project overloading-only member. Call typing must answer from the
    /// receiver, not from the first-definer original (rigor-rs#1390).
    pub fn has_project_overload_continuation(&self, class_name: &str, method: &str) -> bool {
        let (chain, _) = self.instance_chain(class_name);
        self.project_overload_continuation(&chain, method)
    }

    fn resolve_singleton_state(&self, qname: &str, method: &str) -> SingletonStateOutcome {
        let (layers, ok) = self.qualified_singleton_layers(qname);
        if !ok || layers.is_empty() {
            return SingletonStateOutcome::Invalid;
        }
        let base_key = if self.qualified.get(qname).is_some_and(|e| e.is_module) {
            "Module"
        } else {
            "Class"
        };
        let mut visits: HashSet<(usize, &'static str)> = HashSet::new();
        self.resolve_singleton_state_in_prefix(
            &layers,
            layers.len(),
            method,
            base_key,
            &mut visits,
        )
    }

    fn singleton_base_state(
        &self,
        base_key: &'static str,
        method: &str,
    ) -> Option<SingletonMethodState> {
        let entry = self.qualified.get_key_value(base_key)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, entry.0, method)?;
        let overloads = self.qualified_method_overloads(base_key, method)?;
        Some(SingletonMethodState {
            target: SingletonTarget {
                entry: base_key,
                method: target.method,
                kind: SingletonLayerKind::InstanceOwn,
                subst: Vec::new(),
            },
            overloads,
            continued: false,
        })
    }

    fn layer_direct_method_key(
        &self,
        layer: &SingletonLayer,
        method: &str,
    ) -> Option<&'static str> {
        match layer.kind {
            SingletonLayerKind::SingletonOwn => {
                let entry = self.qualified.get(layer.entry)?;
                entry
                    .singleton_methods
                    .get_key_value(method)
                    .map(|(&k, _)| k)
                    .or_else(|| entry.singleton_attr_methods.get(method).copied())
            }
            SingletonLayerKind::InstanceOwn => {
                let entry = self.qualified.get(layer.entry)?;
                entry
                    .methods
                    .get_key_value(method)
                    .map(|(&k, _)| k)
                    .or_else(|| entry.attr_methods.get(method).copied())
            }
            SingletonLayerKind::Interface => self
                .interface_members
                .get(layer.entry)?
                .methods
                .get_key_value(method)
                .map(|(&k, _)| k),
        }
    }

    fn layer_alias_target(
        &self,
        layer: &SingletonLayer,
        method: &str,
    ) -> Option<(&'static str, &'static str)> {
        match layer.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(layer.entry)?
                .singleton_aliases
                .get_key_value(method)
                .map(|(&new, &old)| (new, old)),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(layer.entry)?
                .aliases
                .get_key_value(method)
                .map(|(&new, &old)| (new, old)),
            SingletonLayerKind::Interface => None,
        }
    }

    fn layer_direct_overloads(
        &self,
        layer: &SingletonLayer,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        let raw: &[OverloadSignature] = match layer.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(layer.entry)?
                .singleton_method_overloads
                .get(method)
                .map(Vec::as_slice)?,
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(layer.entry)?
                .method_overloads
                .get(method)
                .map(Vec::as_slice)?,
            SingletonLayerKind::Interface => self
                .interface_members
                .get(layer.entry)?
                .method_overloads
                .get(method)
                .map(Vec::as_slice)?,
        };
        Some(
            raw.iter()
                .map(|ov| Self::substitute_overload(ov, &layer.subst))
                .collect(),
        )
    }

    fn layer_is_overloading_only(&self, layer: &SingletonLayer, method: &str) -> bool {
        match layer.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(layer.entry)
                .is_some_and(|e| e.is_overloading_only_singleton(method)),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(layer.entry)
                .is_some_and(|e| e.is_overloading_only_method(method)),
            SingletonLayerKind::Interface => false,
        }
    }

    fn state_for_singleton_target(&self, target: SingletonTarget) -> Option<SingletonMethodState> {
        let raw = self.target_overloads_raw(&target)?;
        let overloads = raw
            .iter()
            .map(|ov| Self::substitute_overload(ov, &target.subst))
            .collect();
        Some(SingletonMethodState {
            target,
            overloads,
            continued: false,
        })
    }

    fn resolve_singleton_state_in_prefix(
        &self,
        layers: &[SingletonLayer],
        prefix_len: usize,
        method: &str,
        base_key: &'static str,
        visits: &mut HashSet<(usize, &'static str)>,
    ) -> SingletonStateOutcome {
        for idx in (0..prefix_len).rev() {
            let layer = &layers[idx];
            if let Some(key) = self.layer_direct_method_key(layer, method) {
                let overloads = self.layer_direct_overloads(layer, key).unwrap_or_default();
                if self.layer_is_overloading_only(layer, key) {
                    let prev = match self.resolve_singleton_state_in_prefix(
                        layers,
                        idx,
                        method,
                        base_key,
                        visits,
                    ) {
                        SingletonStateOutcome::Absent => self
                            .singleton_base_state(base_key, method)
                            .map_or(SingletonStateOutcome::Absent, SingletonStateOutcome::Found),
                        other => other,
                    };
                    return match prev {
                        SingletonStateOutcome::Found(prev) => {
                            let mut merged = overloads;
                            merged.extend(prev.overloads);
                            SingletonStateOutcome::Found(SingletonMethodState {
                                target: prev.target,
                                overloads: merged,
                                continued: true,
                            })
                        }
                        SingletonStateOutcome::Absent
                        | SingletonStateOutcome::Invalid => SingletonStateOutcome::Invalid,
                    };
                }
                return SingletonStateOutcome::Found(SingletonMethodState {
                    target: SingletonTarget {
                        entry: layer.entry,
                        method: key,
                        kind: layer.kind,
                        subst: layer.subst.clone(),
                    },
                    overloads,
                    continued: false,
                });
            }
            if let Some((alias_key, old)) = self.layer_alias_target(layer, method) {
                return self.resolve_singleton_alias_state(
                    layers,
                    idx,
                    alias_key,
                    old,
                    base_key,
                    visits,
                );
            }
        }
        SingletonStateOutcome::Absent
    }

    fn resolve_singleton_alias_state(
        &self,
        layers: &[SingletonLayer],
        idx: usize,
        alias_method: &'static str,
        old: &'static str,
        base_key: &'static str,
        visits: &mut HashSet<(usize, &'static str)>,
    ) -> SingletonStateOutcome {
        if !visits.insert((idx, alias_method)) {
            return SingletonStateOutcome::Invalid;
        }
        let layer = &layers[idx];
        let out = (|| {
            if self.layer_direct_method_key(layer, old).is_some() {
                // A self-alias (`alias p p`) resolves against the inherited /
                // earlier-layer original, never its own alias key.
                if old == alias_method {
                    return self.resolve_singleton_state_in_prefix(
                        layers,
                        idx,
                        old,
                        base_key,
                        visits,
                    );
                }
                return self.resolve_singleton_state_in_prefix(
                    layers,
                    idx + 1,
                    old,
                    base_key,
                    visits,
                );
            }
            if old != alias_method {
                if let Some((next_key, next_old)) = self.layer_alias_target(layer, old) {
                    return self.resolve_singleton_alias_state(
                        layers,
                        idx,
                        next_key,
                        next_old,
                        base_key,
                        visits,
                    );
                }
            }
            match self.resolve_singleton_state_in_prefix(
                layers, idx, old, base_key, visits,
            ) {
                SingletonStateOutcome::Found(state) => SingletonStateOutcome::Found(state),
                SingletonStateOutcome::Invalid => SingletonStateOutcome::Invalid,
                SingletonStateOutcome::Absent => {
                    if layer.kind == SingletonLayerKind::InstanceOwn {
                        if let Some(target) =
                            self.resolve_singleton_self_type_target(layer.entry, old)
                        {
                            if let Some(state) = self.state_for_singleton_target(target) {
                                return SingletonStateOutcome::Found(state);
                            }
                        }
                    }
                    SingletonStateOutcome::Absent
                }
            }
        })();
        visits.remove(&(idx, alias_method));
        out
    }

    fn resolve_singleton_self_type_target(
        &self,
        module_key: &'static str,
        method: &str,
    ) -> Option<SingletonTarget> {
        let entry = self.qualified.get(module_key)?;
        if !entry.is_module {
            return None;
        }
        let target_from_resolved = |resolved: ResolvedMethod| -> Option<SingletonTarget> {
            match resolved.table {
                MethodTable::Qualified => Some(SingletonTarget {
                    entry: resolved.owner,
                    method: resolved.method,
                    kind: SingletonLayerKind::InstanceOwn,
                    subst: Vec::new(),
                }),
                MethodTable::Interface => Some(SingletonTarget {
                    entry: resolved.owner,
                    method: resolved.method,
                    kind: SingletonLayerKind::Interface,
                    subst: Vec::new(),
                }),
                MethodTable::Short => None,
            }
        };
        if entry.self_types_written.is_empty() {
            let object = self.qualified.get_key_value("Object").map(|(&k, _)| k)?;
            let resolved =
                self.resolve_method_on_key(MethodTable::Qualified, object, method)?;
            return target_from_resolved(resolved);
        }
        for (w, ctx) in entry.self_types_written.iter().rev() {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                let iface = self.resolve_interface_key(w, ctx)?;
                let members = self.interface_members.get(iface)?;
                if let Some((&name, _)) = members.methods.get_key_value(method) {
                    return Some(SingletonTarget {
                        entry: iface,
                        method: name,
                        kind: SingletonLayerKind::Interface,
                        subst: Vec::new(),
                    });
                }
                continue;
            }
            if self.resolve_interface_key(w, ctx).is_some_and(|k| {
                self.interface_members.contains_key(k)
            }) {
                let iface = self.resolve_interface_key(w, ctx)?;
                let members = self.interface_members.get(iface)?;
                if let Some((&name, _)) = members.methods.get_key_value(method) {
                    return Some(SingletonTarget {
                        entry: iface,
                        method: name,
                        kind: SingletonLayerKind::Interface,
                        subst: Vec::new(),
                    });
                }
                continue;
            }
            let target = self.resolve_written_ref(w, ctx)?;
            if !self.qualified.contains_key(target) {
                return None;
            }
            if let Some(resolved) =
                self.resolve_method_on_key(MethodTable::Qualified, target, method)
            {
                return target_from_resolved(resolved);
            }
        }
        None
    }

    fn target_method_slot(&self, target: &SingletonTarget) -> Option<StoredMethodDef> {
        match target.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(target.entry)?
                .singleton_methods
                .get(target.method)
                .copied(),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(target.entry)?
                .methods
                .get(target.method)
                .copied(),
            SingletonLayerKind::Interface => self
                .interface_members
                .get(target.entry)?
                .methods
                .get(target.method)
                .copied(),
        }
    }

    fn target_overloads_raw(
        &self,
        target: &SingletonTarget,
    ) -> Option<&[OverloadSignature]> {
        match target.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(target.entry)?
                .singleton_method_overloads
                .get(target.method)
                .map(Vec::as_slice),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(target.entry)?
                .method_overloads
                .get(target.method)
                .map(Vec::as_slice),
            SingletonLayerKind::Interface => self
                .interface_members
                .get(target.entry)?
                .method_overloads
                .get(target.method)
                .map(Vec::as_slice),
        }
    }

    fn target_tuple_returns(
        &self,
        target: &SingletonTarget,
    ) -> Option<&[RbsReturnShape]> {
        match target.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(target.entry)?
                .singleton_tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(target.entry)?
                .tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
            SingletonLayerKind::Interface => self
                .interface_members
                .get(target.entry)?
                .tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
        }
    }

    fn target_block_free_raw(&self, target: &SingletonTarget) -> Option<&'static str> {
        match target.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(target.entry)?
                .singleton_block_free_returns
                .get(target.method)
                .copied(),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(target.entry)?
                .block_free_returns
                .get(target.method)
                .copied(),
            SingletonLayerKind::Interface => self
                .interface_members
                .get(target.entry)?
                .block_free_returns
                .get(target.method)
                .copied(),
        }
    }

    fn target_is_void(&self, target: &SingletonTarget) -> bool {
        match target.kind {
            SingletonLayerKind::SingletonOwn => self
                .qualified
                .get(target.entry)
                .is_some_and(|e| e.void_singleton_methods.contains(target.method)),
            SingletonLayerKind::InstanceOwn => self
                .qualified
                .get(target.entry)
                .is_some_and(|e| e.void_methods.contains(target.method)),
            SingletonLayerKind::Interface => self
                .interface_members
                .get(target.entry)
                .is_some_and(|m| m.void_methods.contains(target.method)),
        }
    }

    fn retained_flat_return(t: &RetainedParamType) -> Option<(&'static str, bool)> {
        let inner = match t {
            RetainedParamType::ClassInstance(name, _) => return Some((*name, false)),
            RetainedParamType::Optional(inner) => inner.as_ref(),
            _ => return None,
        };
        match inner {
            RetainedParamType::ClassInstance(name, _) => Some((*name, true)),
            _ => None,
        }
    }

    /// The arity envelope agreed across a merged overload list (rigor-rs#1368):
    /// the union of the reference's per-overload envelopes, ineligible as a
    /// whole when any overload carries a required keyword or trailing
    /// positional (the `arity_eligible?` gate).
    fn overloads_arity(overloads: &[OverloadSignature]) -> ArityEnvelope {
        if overloads.is_empty() {
            return None;
        }
        let mut min: Option<usize> = None;
        let mut max: usize = 0;
        let mut variadic = false;
        let mut ineligible = false;
        for ov in overloads {
            if ov.has_required_keywords || ov.has_trailing_positionals {
                ineligible = true;
            }
            let required = ov.required_positionals.len();
            min = Some(min.map_or(required, |m| m.min(required)));
            if ov.has_rest_positionals {
                variadic = true;
            } else {
                max = max.max(required + ov.optional_positionals.len());
            }
        }
        if ineligible {
            None
        } else {
            Some((min.unwrap_or(0), if variadic { None } else { Some(max) }))
        }
    }

    /// The flat return agreed by every overload after applying `subst`, with
    /// the all-overloads-agree discipline of [`method_signature`]. `None` when
    /// any overload disagrees or returns a shape the flat slot cannot name.
    fn overloads_flat_return(
        &self,
        overloads: &[OverloadSignature],
        subst: &[(&'static str, RetainedParamType)],
    ) -> Option<(&'static str, bool)> {
        let mut agreed: Option<Option<(&'static str, bool)>> = None;
        for ov in overloads {
            let subst = Self::subst_without_method_params(ov, subst);
            let ty = ov.return_type.substitute_vars(&subst);
            let this = Self::retained_flat_return(&ty);
            match agreed {
                None => agreed = Some(this),
                Some(prev) if prev == this => {}
                Some(_) => return None,
            }
        }
        agreed.flatten().map(|(name, nilable)| {
            (name.strip_prefix("::").unwrap_or(name), nilable)
        })
    }

    /// The block-free return agreed by the overloads with no block clause,
    /// when at least one block-bearing overload exists — the substitution-
    /// aware twin of the stored `block_free_returns` slot.
    fn retained_return_shape(t: &RetainedParamType) -> RbsReturnShape {
        match t {
            RetainedParamType::ClassInstance(name, _) => RbsReturnShape::Class(name),
            RetainedParamType::Tuple(elems) => RbsReturnShape::Tuple(
                elems.iter().map(Self::retained_return_shape).collect(),
            ),
            _ => RbsReturnShape::Unknown,
        }
    }

    /// The tuple return agreed by every overload (all must return a tuple with
    /// the same element shapes) — the merged-overload twin of the stored
    /// `tuple_returns` slot.
    fn overloads_tuple_return(
        overloads: &[OverloadSignature],
    ) -> Option<Vec<RbsReturnShape>> {
        let mut agreed: Option<Option<Vec<RbsReturnShape>>> = None;
        for ov in overloads {
            let this = match &ov.return_type {
                RetainedParamType::Tuple(elems) => Some(
                    elems
                        .iter()
                        .map(Self::retained_return_shape)
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            };
            match &agreed {
                None => agreed = Some(this),
                Some(prev) if *prev == this => {}
                Some(_) => return None,
            }
        }
        agreed.flatten()
    }

    fn overloads_block_free_return(
        &self,
        overloads: &[OverloadSignature],
        subst: &[(&'static str, RetainedParamType)],
    ) -> Option<&'static str> {
        let mut has_block = false;
        let mut agreed: Option<Option<&'static str>> = None;
        for ov in overloads {
            if ov.has_block {
                has_block = true;
                continue;
            }
            let subst = Self::subst_without_method_params(ov, subst);
            let ty = ov.return_type.substitute_vars(&subst);
            let this = match ty {
                RetainedParamType::ClassInstance(name, _) => Some(name),
                _ => None,
            };
            match agreed {
                None => agreed = Some(this),
                Some(prev) if prev == this => {}
                Some(_) => return None,
            }
        }
        if !has_block {
            return None;
        }
        agreed
            .flatten()
            .map(|name| name.strip_prefix("::").unwrap_or(name))
    }

    /// RBS's `MethodType#sub` drops the method's OWN type parameters from the
    /// substitution map before applying it (`sub = s.without(*type_param_names)`),
    /// so a method-level `[T]` shadows a module/class `T` in its parameters,
    /// return type, block and parameter bounds (rigor-rs#1367).
    fn subst_without_method_params(
        ov: &OverloadSignature,
        subst: &[(&'static str, RetainedParamType)],
    ) -> Vec<(&'static str, RetainedParamType)> {
        if ov.type_param_names.is_empty() {
            return subst.to_vec();
        }
        subst
            .iter()
            .filter(|(name, _)| !ov.type_param_names.contains(name))
            .cloned()
            .collect()
    }

    fn substitute_overload(
        ov: &OverloadSignature,
        subst: &[(&'static str, RetainedParamType)],
    ) -> OverloadSignature {
        if subst.is_empty() {
            return ov.clone();
        }
        let subst = Self::subst_without_method_params(ov, subst);
        if subst.is_empty() {
            return ov.clone();
        }
        let mut out = ov.clone();
        out.required_positionals = out
            .required_positionals
            .iter()
            .map(|p| p.substitute_vars(&subst))
            .collect();
        out.optional_positionals = out
            .optional_positionals
            .iter()
            .map(|p| p.substitute_vars(&subst))
            .collect();
        out.required_keywords = out
            .required_keywords
            .iter()
            .map(|(name, p)| (*name, p.substitute_vars(&subst)))
            .collect();
        out.optional_keywords = out
            .optional_keywords
            .iter()
            .map(|(name, p)| (*name, p.substitute_vars(&subst)))
            .collect();
        out.rest_keyword = out.rest_keyword.as_ref().map(|p| p.substitute_vars(&subst));
        out.return_type = out.return_type.substitute_vars(&subst);
        out.return_shape = substitute_const_shape(&out.return_shape, &subst);
        if let Some((_, RetainedParamType::ClassInstance(name, _))) =
            subst.iter().find(|(n, _)| *n == out.return_form.as_str())
        {
            out.return_form = (*name).to_string();
        }
        out.type_param_bounds = out
            .type_param_bounds
            .iter()
            .map(|(name, bound)| (*name, bound.substitute_vars(&subst)))
            .collect();
        out
    }

    fn target_flat_return(
        &self,
        target: &SingletonTarget,
        queried_key: &'static str,
    ) -> Option<(&'static str, bool)> {
        if let Some((ret, _arity, flag)) = self.target_method_slot(target) {
            match target.kind {
                SingletonLayerKind::SingletonOwn => {
                    let entry = self.qualified.get(target.entry)?;
                    let nilable = entry.nilable_singleton_methods.contains(target.method);
                    if flag {
                        return Some((queried_key, nilable));
                    }
                    if let Some(ret) = ret {
                        if let Some(resolved) =
                            self.resolve_member_type_ref(target.entry, ret)
                        {
                            return Some((resolved, nilable));
                        }
                    }
                }
                SingletonLayerKind::InstanceOwn => {
                    if ret == Some(SELF_RETURN) {
                        return None;
                    }
                    if let Some(ret) = ret {
                        if let Some(resolved) =
                            self.resolve_member_type_ref(target.entry, ret)
                        {
                            return Some((resolved, flag));
                        }
                    }
                }
                SingletonLayerKind::Interface => {
                    if ret == Some(SELF_RETURN) {
                        return None;
                    }
                    if let Some(ret) = ret {
                        if let Some(resolved) = self.resolve_interface_member_type_ref(
                            target.entry,
                            target.method,
                            ret,
                        ) {
                            return Some((resolved, flag));
                        }
                    }
                }
            }
        }
        let overloads = self.target_overloads_raw(target)?;
        self.overloads_flat_return(overloads, &target.subst)
    }

    fn singleton_state_flat_return(
        &self,
        state: &SingletonMethodState,
        queried_key: &'static str,
    ) -> Option<(&'static str, bool)> {
        if state.continued {
            self.overloads_flat_return(&state.overloads, &[])
        } else {
            self.target_flat_return(&state.target, queried_key)
        }
    }

    /// [`Self::qualified_singleton_chain`] plus the COMPLETENESS bit
    /// [`Self::qualified_ancestors`] carries: `false` when the walk stopped
    /// early — an unresolvable superclass reference, a module sitting where a
    /// superclass points, a hard-unbuildable entry, a def-nil entry at the
    /// walk's own start, or a superclass cycle (the reference's
    /// `RBS::RecursiveAncestorError` — the receiver degrades to `Dynamic[top]`
    /// there). A prefix is still returned for the presence side (a hit on it
    /// is genuinely on the surface); a MISS on a truncated chain is
    /// inconclusive, so [`Self::qualified_class_has_singleton_method`] must
    /// not witness absence over it.
    fn qualified_singleton_chain(&self, qname: &str) -> (Vec<&'static str>, bool) {
        let mut chain: Vec<&'static str> = Vec::new();
        let Some((&start, _)) = self.qualified.get_key_value(qname) else {
            return (chain, false);
        };
        let mut seen: HashSet<&'static str> = HashSet::new();
        let mut complete = true;
        let mut cur = Some(start);
        let mut at_start = true;
        while let Some(key) = cur {
            let Some(entry) = self.qualified.get(key) else {
                complete = false;
                break;
            };
            // A `singleton_def_nil` ancestor contributes empty surface but
            // leaves the class's own singleton build standing — `String.zork`
            // fires through a nil `Kernel` singleton def (rigor-rs#493). At
            // the walk's own START a def-nil entry is still inconclusive,
            // mirroring `collect_qualified`'s `at_start` rule: the nil def
            // IS the receiver's surface, so a miss on it must not witness.
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || at_start) {
                complete = false;
                break;
            }
            if !seen.insert(key) {
                // A superclass BACK edge — the reference's
                // `RBS::RecursiveAncestorError`, whose receiver degrades —
                // so the chain is a prefix and inconclusive.
                complete = false;
                break;
            }
            chain.push(key);
            cur = match &entry.superclass_written {
                Some((w, ctx)) => match self.resolve_written_ref(w, ctx) {
                    Some(s) => Some(s),
                    None => {
                        complete = false;
                        break;
                    }
                },
                None => self.qualified_default_superclass(key, entry),
            };
            // `build_singleton` fails the same way on a module superclass —
            // see `collect_qualified`.
            if let Some(s) = cur {
                if self.qualified.get(s).is_some_and(|e| e.is_module) {
                    complete = false;
                    break;
                }
            }
            at_start = false;
        }
        (chain, complete)
    }

    /// First-definer-wins method lookup over a QUALIFIED chain, resolving
    /// instance `alias`es exactly like [`Self::lookup_on_chain_depth`] but over
    /// the qualified registry, and additionally reporting WHICH entry defined
    /// the method (its member contexts resolve the return leaf).
    fn qualified_lookup_on_chain(
        &self,
        chain: &[&'static str],
        method: &str,
        _depth: usize,
    ) -> Option<(&'static str, StoredMethodDef)> {
        let target = self.resolve_method_on_chain(MethodTable::Qualified, chain, method)?;
        let slot = self.resolved_slot(target)?;
        Some((target.owner, slot))
    }

    /// The qualified twin of the [`Self::method_return`] /
    /// [`Self::method_return_nilable`] core: `(resolved return key, nilable)`.
    /// [`SELF_RETURN`] resolves against the QUALIFIED receiver (`-> self` on
    /// `Digest::Base#reset` queried as `Digest::SHA256` yields
    /// `Digest::SHA256`); any other leaf resolves through the DEFINER's member
    /// contexts (or, for an interface self-type original, the interface's
    /// member contexts).
    fn qualified_method_return_core(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        if self.instance_receiver_failed(qname) {
            return None;
        }
        let (&key, _) = self.qualified.get_key_value(qname)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        // rigor-rs#1390: an overloading-only member's flat slot is its own
        // overloads. The reference's definition is those overloads prepended
        // to whatever the receiver had already imported, so a disagreeing
        // return declines here and the call-shape selector answers.
        if self.target_is_overloading_only_method(target) {
            if let InstanceStateOutcome::Found(state) =
                self.resolve_instance_state(qname, method)
            {
                return self.overloads_flat_return(&state.overloads, &[]);
            }
        }
        let (ret, _, nilable) = self.resolved_slot(target)?;
        let ret = ret?;
        if ret == SELF_RETURN {
            return self.qualified.get_key_value(qname).map(|(&k, _)| (k, nilable));
        }
        let resolved = match target.table {
            MethodTable::Interface => {
                self.resolve_interface_member_type_ref(target.owner, target.method, ret)
            }
            _ => self.resolve_member_type_ref(target.owner, ret),
        };
        resolved.map(|r| (r, nilable))
    }

    /// The qualified twin of [`Self::method_tuple_return`]: first definer wins
    /// over the qualified chain (aliases resolved in their declaring entry's
    /// context); shapes pass through only when every element name is
    /// self-resolving (see [`Self::tuple_shapes_self_resolving`]).
    fn qualified_method_tuple_return(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<&[RbsReturnShape]> {
        if self.instance_receiver_failed(qname) {
            return None;
        }
        let (&key, _) = self.qualified.get_key_value(qname)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        let shapes = self.resolved_tuple(target)?;
        let self_resolving = match target.table {
            MethodTable::Interface => {
                self.tuple_shapes_self_resolving_interface(target.owner, target.method, shapes)
            }
            _ => self.tuple_shapes_self_resolving(target.owner, shapes),
        };
        self_resolving.then_some(shapes)
    }

    /// The qualified twin of [`Self::method_return_is_void`].
    fn qualified_method_return_is_void(&self, qname: &str, method: &str) -> bool {
        if self.instance_receiver_failed(qname) {
            return false;
        }
        let Some((&key, _)) = self.qualified.get_key_value(qname) else {
            return false;
        };
        self.resolve_method_on_key(MethodTable::Qualified, key, method)
            .is_some_and(|t| self.resolved_is_void(t))
    }

    /// The qualified twin of [`Self::method_return_with_block`]; a `self` block
    /// return yields the QUALIFIED receiver key.
    fn qualified_method_return_with_block(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<&'static str> {
        if self.instance_receiver_failed(qname) {
            return None;
        }
        let (&key, _) = self.qualified.get_key_value(qname)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        let ret = self.resolved_block_return(target)?;
        if ret == SELF_RETURN {
            self.qualified.get_key_value(qname).map(|(&k, _)| k)
        } else {
            match target.table {
                MethodTable::Interface => {
                    self.resolve_interface_member_type_ref(target.owner, target.method, ret)
                }
                _ => self.resolve_member_type_ref(target.owner, ret),
            }
        }
    }

    /// The qualified twin of [`Self::method_return_block_free`]; a `self`
    /// return yields the QUALIFIED receiver key.
    fn qualified_method_return_block_free(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<&'static str> {
        let (&key, _) = self.qualified.get_key_value(qname)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        let ret = self.resolved_block_free_return(target)?;
        if ret == SELF_RETURN {
            self.qualified.get_key_value(qname).map(|(&k, _)| k)
        } else {
            match target.table {
                MethodTable::Interface => {
                    self.resolve_interface_member_type_ref(target.owner, target.method, ret)
                }
                _ => self.resolve_member_type_ref(target.owner, ret),
            }
        }
    }

    /// The qualified twin of [`Self::singleton_method_return_inner`]: walk the
    /// qualified singleton chain; the first entry defining the method wins. An
    /// `-> instance` return late-binds to the QUALIFIED queried class
    /// (`Digest::Class.file: -> instance` called as `Digest::SHA256.file`
    /// yields `Digest::SHA256`); a concrete leaf resolves through the
    /// DEFINER's member contexts; a singleton alias resolves through its
    /// target on the QUERIED class (instance-binding preserved).
    fn qualified_singleton_method_return(
        &self,
        qname: &str,
        method: &str,
        depth: usize,
    ) -> Option<&'static str> {
        let (ret, nilable) =
            self.qualified_singleton_method_return_nilable(qname, method, depth)?;
        // See `singleton_method_return_inner`: never discard the nil bit and
        // hand the caller a bare nominal for a `T?` return (rigor-rs#1367).
        if nilable {
            return None;
        }
        Some(ret)
    }

    /// [`Self::qualified_singleton_method_return`] with the definer's nil bit
    /// (`nilable_singleton_methods`) — `(return, nilable)`. The target is
    /// resolved over the full chronological singleton layers (own singleton
    /// members, extended modules, superclass chain), with aliases bound in
    /// their declaring definition's context (rigor-rs#1360).
    fn qualified_singleton_method_return_nilable(
        &self,
        qname: &str,
        method: &str,
        _depth: usize,
    ) -> Option<(&'static str, bool)> {
        let (&self_key, _) = self.qualified.get_key_value(qname)?;
        let state = match self.resolve_singleton_state(qname, method) {
            SingletonStateOutcome::Found(state) => state,
            _ => return None,
        };
        self.singleton_state_flat_return(&state, self_key)
    }

    /// The qualified twin of [`Self::singleton_method_tuple_return`].
    fn qualified_singleton_tuple_return(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<&[RbsReturnShape]> {
        self.qualified.get(qname)?;
        let state = match self.resolve_singleton_state(qname, method) {
            SingletonStateOutcome::Found(state) if !state.continued => state,
            _ => return None,
        };
        let target = state.target;
        let shapes = self.target_tuple_returns(&target)?;
        let self_resolving = match target.kind {
            SingletonLayerKind::Interface => self.tuple_shapes_self_resolving_interface(
                target.entry,
                target.method,
                shapes,
            ),
            _ => self.tuple_shapes_self_resolving(target.entry, shapes),
        };
        self_resolving.then_some(shapes)
    }

    /// The qualified twin of [`Self::singleton_method_return_block_free`].
    /// Aliases and extended modules resolve through the same chronological
    /// layer walk as the flat return lookup (rigor-rs#1360).
    fn qualified_singleton_method_return_block_free(
        &self,
        qname: &str,
        method: &str,
        _depth: usize,
    ) -> Option<&'static str> {
        let (&self_key, _) = self.qualified.get_key_value(qname)?;
        let state = match self.resolve_singleton_state(qname, method) {
            SingletonStateOutcome::Found(state) => state,
            _ => return None,
        };
        if state.continued {
            return self.overloads_block_free_return(&state.overloads, &[]);
        }
        let target = state.target;
        let resolve_ret = |ret: &'static str| -> Option<&'static str> {
            match target.kind {
                SingletonLayerKind::SingletonOwn => {
                    if ret == SELF_RETURN {
                        Some(self_key)
                    } else {
                        self.resolve_member_type_ref(target.entry, ret)
                    }
                }
                SingletonLayerKind::InstanceOwn => {
                    if ret == SELF_RETURN {
                        None
                    } else {
                        self.resolve_member_type_ref(target.entry, ret)
                    }
                }
                SingletonLayerKind::Interface => {
                    if ret == SELF_RETURN {
                        None
                    } else {
                        self.resolve_interface_member_type_ref(
                            target.entry,
                            target.method,
                            ret,
                        )
                    }
                }
            }
        };
        if let Some(ret) = self.target_block_free_raw(&target) {
            if let Some(resolved) = resolve_ret(ret) {
                return Some(resolved);
            }
        }
        // The stored slot already encodes the reference's block-free collapse
        // for non-generic methods; only a substituted (generic) extension can
        // make a variable block-free return concrete.
        if target.subst.is_empty() {
            return None;
        }
        let overloads = self.target_overloads_raw(&target)?;
        self.overloads_block_free_return(overloads, &target.subst)
    }

    /// The qualified twin of [`Self::singleton_method_is_void`].
    fn qualified_singleton_is_void(&self, qname: &str, method: &str) -> bool {
        if !self.qualified.contains_key(qname) {
            return false;
        }
        match self.resolve_singleton_state(qname, method) {
            SingletonStateOutcome::Found(state) if state.continued => {
                !state.overloads.is_empty()
                    && state.overloads.iter().all(|ov| {
                        matches!(&ov.return_type, RetainedParamType::Other(s) if s.trim() == "void")
                    })
            }
            SingletonStateOutcome::Found(state) => self.target_is_void(&state.target),
            _ => false,
        }
    }

    /// rigor-rs#817: the qualified twin of [`Self::method_overloads`] — the
    /// per-overload shapes of `qname#method`, first definer wins over the
    /// QUALIFIED instance definition, resolving instance `alias`es in each
    /// declaring entry's own context (rigor-rs#1302). The short-key walk cannot
    /// answer for a namespaced receiver (`A::X` is keyed `X` there, merged with
    /// every same-leaf class). A receiver whose definition the port knows failed
    /// to build declines via the full-definition resolver.
    pub fn qualified_method_overloads(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        let (_, complete) = self.qualified_ancestors(qname);
        if !complete {
            return None;
        }
        let (&key, _) = self.qualified.get_key_value(qname)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        if !self.target_is_overloading_only_method(target) {
            return self.resolved_overloads(target).map(<[OverloadSignature]>::to_vec);
        }
        match self.resolve_instance_state(qname, method) {
            InstanceStateOutcome::Found(state) => {
                if state.overloads.is_empty() {
                    None
                } else {
                    Some(state.overloads)
                }
            }
            _ => None,
        }
    }

    /// rigor-rs#817/#1360: the qualified twin of
    /// [`Self::singleton_method_overloads`] — the per-overload shapes of
    /// `qname.method` over the full chronological singleton layers (own
    /// singleton members, extended modules with their type arguments
    /// substituted, superclass chain), with aliases bound in their declaring
    /// definition's context. `None` unless the surface is complete (see
    /// [`Self::qualified_method_overloads`]).
    pub fn qualified_singleton_method_overloads(
        &self,
        qname: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        if self.singleton_receiver_failed(qname) {
            return None;
        }
        match self.resolve_singleton_state(qname, method) {
            SingletonStateOutcome::Found(state) => {
                if state.overloads.is_empty() {
                    None
                } else {
                    Some(state.overloads)
                }
            }
            SingletonStateOutcome::Invalid => None,
            SingletonStateOutcome::Absent => {
                // The qualified twin of [`Self::singleton_method_overloads`]'s
                // base fallback (rigor-rs#812): a namespaced project class
                // object is still a `Class` instance, so
                // `App::Svc.method_defined?` reaches
                // `Module#method_defined?`. The layer walk above covered every
                // own/extended/alias/superclass surface, so a complete miss
                // falls through to the base surface.
                let is_module = self.qualified.get(qname).is_some_and(|e| e.is_module);
                self.base_singleton_method_overloads(is_module, method)
            }
        }
    }

    /// Select the singleton overloads matching one call shape (arity, block,
    /// argument classes) using the reference `OverloadSelector` order
    /// (rigor-rs#1368). Used by the project-sig singleton return tier so a
    /// merged continuation picks the same overload the reference does.
    pub fn select_singleton_overloads_for_call(
        &self,
        qname: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<Vec<OverloadSignature>> {
        let overloads = if self.qualified.contains_key(qname) {
            self.qualified_singleton_method_overloads(qname, method)?
        } else {
            self.singleton_method_overloads(qname, method)?
        };
        let selected = self.select_overloads_for_shape(
            qname,
            &overloads,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            self.project_sig_owns_singleton_method(qname, method),
        );
        Some(selected.into_iter().cloned().collect())
    }

    /// The instance-method twin of [`Self::select_singleton_overloads_for_call`]:
    /// select the overloads of `qname#method` that admit this call shape through
    /// the same `select_overloads_for_shape` the instance return path already
    /// uses. A project-`sig/` union or optional-union return keeps its selected
    /// overload's retained shape (including a keyword-bearing call's positional
    /// count) instead of collapsing in the flat slot.
    pub fn select_instance_overloads_for_call(
        &self,
        qname: &str,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<Vec<OverloadSignature>> {
        let overloads = if self.qualified.contains_key(qname) {
            self.qualified_method_overloads(qname, method)?
        } else {
            self.method_overloads(qname, method)?
        };
        let selected = self.select_overloads_for_shape(
            qname,
            &overloads,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            self.project_sig_owns_instance_method(qname, method),
        );
        Some(selected.into_iter().cloned().collect())
    }

    // -- Issue #168: project-signature receiver dispatch --------------------

    /// Whether `name` is a type the missing-referenced-type pass SYNTHESIZED
    /// (module/class stubs only — the reference's `synthesized_type_names`,
    /// `names_synthesized_in` over `class_decls`). A receiver typed by one is
    /// `Dynamic[top]` in the reference (`try_synthesized_stub_type`), so every
    /// diagnostic gate must decline it — a synthesized class is empty, but
    /// "empty" is never "proven-absent".
    pub fn is_synthesized_stub(&self, name: &str) -> bool {
        self.synthesized_type_names.contains(name)
    }

    /// Whether a written RBS type name is declared anywhere in the loaded env
    /// (class, module, interface, alias or class alias), using the same
    /// innermost-outward lexical walk as [`Self::resolve_written_ref`]. This
    /// deliberately answers only "declared?", not "buildable?" — the
    /// definition-failure classifier uses it to distinguish a missing name
    /// (an exact `No*FoundError`) from a declared-but-wrong-kind name (a
    /// failure shape this slice declines).
    fn type_name_known(&self, written: &str, ctx: &[&'static str]) -> bool {
        if let Some(abs) = written.strip_prefix("::") {
            return self.type_names.contains(abs);
        }
        let mut segs = written.split("::");
        let Some(head) = segs.next() else {
            return false;
        };
        let mut cur: Option<&'static str> = None;
        for cand in ctx
            .iter()
            .rev()
            .map(|scope| format!("{scope}::{head}"))
            .chain(std::iter::once(head.to_string()))
        {
            if let Some(&hit) = self.type_names.get(cand.as_str()) {
                cur = Some(hit);
                break;
            }
        }
        let Some(mut cur) = cur else {
            return self.type_names.contains(written);
        };
        for seg in segs {
            let cand = format!("{cur}::{seg}");
            if let Some(&hit) = self.type_names.get(cand.as_str()) {
                cur = hit;
            } else {
                return self.type_names.contains(written);
            }
        }
        self.type_names.contains(cur)
    }

    /// rigor-rs#1402: resolve a class/module mixin clause written as an
    /// interface name (`_Named`, `Ns::_I`), using the wider `type_names` set
    /// (which includes interfaces, unlike the class/module-only
    /// [`Self::resolve_written_ref`]). `None` for classes/modules/aliases or
    /// missing names.
    fn resolve_interface_written_ref(
        &self,
        written: &str,
        ctx: &[&'static str],
    ) -> Option<&'static str> {
        let is_interface = |k: &str| {
            k.rsplit("::").next().unwrap_or(k).starts_with('_')
        };
        if let Some(abs) = written.strip_prefix("::") {
            return self
                .type_names
                .get(abs)
                .copied()
                .filter(|k| is_interface(k));
        }
        for scope in ctx.iter().rev() {
            let cand = format!("{scope}::{written}");
            if let Some(&k) = self.type_names.get(cand.as_str()) {
                if is_interface(k) {
                    return Some(k);
                }
            }
        }
        self.type_names
            .get(written)
            .copied()
            .filter(|k| is_interface(k))
    }

    /// Validate the users of a module whose standalone instance definition
    /// fails on an overloading-only member (`InvalidOverloadMethodError`,
    /// rigor-rs#1368). RBS only raises when the module's `define_instance` is
    /// imported into a context with no earlier original: a class that extends
    /// a module after another module/superclass supplying the original builds,
    /// while a class extending it first (or alone) fails on the extender
    /// (`::N#n`, not `::NM#n`). The same holds for includes and prepends.
    fn apply_soft_overload_failures(
        &mut self,
        soft: &HashMap<&'static str, Vec<&'static str>>,
        tracking: &mut DefinitionTracking,
    ) {
        // Mark the failing modules themselves: their own receiver declines,
        // but their declaration tables stay available to rescued contexts.
        for &q in soft.keys() {
            if let Some(entry) = self.qualified.get_mut(q) {
                mark_overload_soft(entry);
            }
            if !q.contains("::") {
                if let Some(entry) = self.classes.get_mut(q) {
                    mark_overload_soft(entry);
                }
            }
        }
        // Reverse reachability over every link that can import a module's
        // `define_instance` contribution (instance includes/prepends/self-types/
        // superclass, and singleton extends).
        let mut rev: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        let mut add_rev = |target: &'static str, user: &'static str| {
            rev.entry(target).or_default().push(user);
        };
        for (&q, entry) in &self.qualified {
            for (w, ctx) in entry
                .includes_written
                .iter()
                .chain(&entry.prepends_written)
                .chain(&entry.extends_written)
            {
                if let Some(target) = self.resolve_written_ref(w, ctx) {
                    add_rev(target, q);
                }
            }
            if let Some((w, ctx)) = &entry.superclass_written {
                if let Some(target) = self.resolve_written_ref(w, ctx) {
                    add_rev(target, q);
                }
            } else if !entry.is_module && q != "BasicObject" {
                if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                    add_rev(object, q);
                }
            }
            if entry.is_module {
                if entry.self_types_written.is_empty() {
                    if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                        add_rev(object, q);
                    }
                } else {
                    for (w, ctx) in &entry.self_types_written {
                        let leaf = w.rsplit("::").next().unwrap_or(w);
                        if leaf.starts_with('_') {
                            continue;
                        }
                        if let Some(target) = self.resolve_written_ref(w, ctx) {
                            if self.qualified.contains_key(target) {
                                add_rev(target, q);
                            }
                        }
                    }
                }
            }
        }
        let mut candidates: HashSet<&'static str> = HashSet::new();
        let mut queue: std::collections::VecDeque<&'static str> =
            soft.keys().copied().collect();
        while let Some(k) = queue.pop_front() {
            if !candidates.insert(k) {
                continue;
            }
            if let Some(users) = rev.get(k) {
                for &u in users {
                    if !candidates.contains(&u) {
                        queue.push_back(u);
                    }
                }
            }
        }
        let mut keys: Vec<&'static str> = candidates.into_iter().collect();
        keys.sort_unstable();
        type OverloadSource = (&'static str, &'static str);
        type ContextFailure = (&'static str, Vec<OverloadSource>, Vec<OverloadSource>);
        let mut failures: Vec<ContextFailure> = Vec::new();
        for q in keys {
            if soft.contains_key(q) {
                continue;
            }
            let mut inst_fail: Vec<(&'static str, &'static str)> = Vec::new();
            let (ilayers, iok) = self.qualified_instance_layers(q);
            if iok {
                for (idx, layer) in ilayers.iter().enumerate() {
                    if layer.kind != SingletonLayerKind::InstanceOwn {
                        continue;
                    }
                    let Some(methods) = soft.get(layer.entry) else { continue };
                    for &m in methods {
                        let mut visits = HashSet::new();
                        let rescued = matches!(
                            self.resolve_instance_state_in_prefix(&ilayers, idx, m, &mut visits),
                            InstanceStateOutcome::Found(_)
                        );
                        if !rescued && !inst_fail.iter().any(|(name, _)| *name == m) {
                            inst_fail.push((m, layer.entry));
                        }
                    }
                }
            }
            let mut sing_fail: Vec<(&'static str, &'static str)> = Vec::new();
            let (slayers, sok) = self.qualified_singleton_layers(q);
            if sok {
                for (idx, layer) in slayers.iter().enumerate() {
                    if layer.kind != SingletonLayerKind::InstanceOwn {
                        continue;
                    }
                    let Some(methods) = soft.get(layer.entry) else { continue };
                    for &m in methods {
                        let base_key = if self.qualified.get(q).is_some_and(|e| e.is_module) {
                            "Module"
                        } else {
                            "Class"
                        };
                        let mut visits = HashSet::new();
                        let prefix = self.resolve_singleton_state_in_prefix(
                            &slayers, idx, m, base_key, &mut visits,
                        );
                        let rescued = matches!(prefix, SingletonStateOutcome::Found(_))
                            || (matches!(prefix, SingletonStateOutcome::Absent)
                                && self.singleton_base_state(base_key, m).is_some());
                        if !rescued && !sing_fail.iter().any(|(name, _)| *name == m) {
                            sing_fail.push((m, layer.entry));
                        }
                    }
                }
            }
            if !inst_fail.is_empty() || !sing_fail.is_empty() {
                failures.push((q, inst_fail, sing_fail));
            }
        }
        for (q, inst_fail, sing_fail) in failures {
            let is_module = self.qualified.get(q).is_some_and(|e| e.is_module);
            let copy_files = |tracking: &mut DefinitionTracking,
                              source: &'static str,
                              method: &'static str,
                              single: bool| {
                if let Some(files) =
                    tracking.member_files.get(&(source, method, false)).cloned()
                {
                    let entry = tracking.member_files.entry((q, method, single)).or_default();
                    for file in files {
                        if !entry.contains(&file) {
                            entry.push(file);
                        }
                    }
                }
            };
            for &(m, source) in &inst_fail {
                copy_files(tracking, source, m, false);
                tracking.invalid_overload_keys.insert((q, m, false));
            }
            for &(m, source) in &sing_fail {
                copy_files(tracking, source, m, true);
                tracking.invalid_overload_keys.insert((q, m, true));
            }
            if !inst_fail.is_empty() {
                let mark = |entry: &mut ClassEntry| {
                    if is_module {
                        mark_overload_soft(entry);
                    } else {
                        blank_unbuildable(entry, true, true);
                    }
                };
                if let Some(entry) = self.qualified.get_mut(q) {
                    mark(entry);
                }
                if !q.contains("::") {
                    if let Some(entry) = self.classes.get_mut(q) {
                        mark(entry);
                    }
                }
            }
            if !sing_fail.is_empty() {
                let mark = |entry: &mut ClassEntry| {
                    blank_unbuildable(entry, false, true);
                };
                if let Some(entry) = self.qualified.get_mut(q) {
                    mark(entry);
                }
                if !q.contains("::") {
                    if let Some(entry) = self.classes.get_mut(q) {
                        mark(entry);
                    }
                }
            }
        }
    }

    /// Compute the exact definition-build failure tuples this slice can
    /// reconstruct. The classifier is deliberately narrow: a failure shape
    /// Compute the exact definition-build failure tuples this slice can
    /// reconstruct. The classifier is deliberately narrow: a failure shape
    /// whose error class, member spelling or source-file union is not known
    /// exactly is `unclassified`, and the caller declines the whole row rather
    /// than printing a partial list.
    fn compute_definition_build_facts(
        &self,
        tracking: &DefinitionTracking,
    ) -> DefinitionBuildFacts {
        #[derive(Clone, Debug)]
        enum BuildStatus {
            Exact {
                error_class: &'static str,
                member: Option<&'static str>,
                files: Vec<&'static str>,
                unresolved: Option<UnresolvedTypeDetail>,
                soft_module: bool,
            },
            Unsupported,
            Builds,
        }

        fn canonical_key(
            error_class: &str,
            member: Option<&str>,
            files: &[&str],
        ) -> (String, String, Vec<String>) {
            (
                error_class.to_string(),
                member.unwrap_or_default().to_string(),
                files.iter().map(|f| (*f).to_string()).collect(),
            )
        }

        fn better(
            left: BuildStatus,
            right: BuildStatus,
        ) -> BuildStatus {
            match (left, right) {
                (BuildStatus::Unsupported, _) | (_, BuildStatus::Unsupported) => {
                    BuildStatus::Unsupported
                }
                (BuildStatus::Builds, other) | (other, BuildStatus::Builds) => other,
                (
                    BuildStatus::Exact { error_class: ae, member: am, files: af, unresolved: au, soft_module: asoft },
                    BuildStatus::Exact { error_class: be, member: bm, files: bf, unresolved: bu, soft_module: bsoft },
                ) => {
                    if canonical_key(ae, am, &af) <= canonical_key(be, bm, &bf) {
                        BuildStatus::Exact { error_class: ae, member: am, files: af, unresolved: au, soft_module: asoft }
                    } else {
                        BuildStatus::Exact { error_class: be, member: bm, files: bf, unresolved: bu, soft_module: bsoft }
                    }
                }
            }
        }

        fn member_files(
            tracking: &DefinitionTracking,
            key: MemberKey,
        ) -> Vec<&'static str> {
            tracking.member_files.get(&key).cloned().unwrap_or_default()
        }

        fn direct_status(
            data: &CoreData,
            qual: &'static str,
            tracking: &DefinitionTracking,
            singleton: bool,
        ) -> BuildStatus {
            let Some(entry) = data.qualified.get(qual) else {
                return BuildStatus::Builds;
            };
            let mut exacts: Vec<BuildStatus> = Vec::new();
            let mut unsupported = false;

            // rigor-rs#1402: an interface alias that fails while importing the
            // interface into this class/module reports the reference's
            // `UnknownMethodAliasError` tuple (alias member file).
            if let Some(failure) = tracking.interface_alias_failures.get(&(qual, singleton)) {
                exacts.push(BuildStatus::Exact {
                    error_class: failure.error_class,
                    member: Some(failure.member),
                    files: failure.files.clone(),
                    unresolved: None,
                    soft_module: false,
                });
            }

            // rigor-rs#1320: an unresolved project member reference on a
            // pre-existing class fails its build with `NoTypeFoundError`.
            // Instance side only: `validate_type_params` runs in
            // `build_instance`, and `unresolved_project_type_failures` records
            // an entry only for an instance-side reference (an unresolved
            // `extend` argument is reported as `singleton_only` instead).
            if !singleton {
                if let Some(fail) = tracking.unresolved_type_failures.get(qual) {
                    exacts.push(BuildStatus::Exact {
                        error_class: "RBS::NoTypeFoundError",
                        member: Some(fail.member),
                        files: vec![fail.file],
                        unresolved: Some(UnresolvedTypeDetail {
                            token: fail.token.to_string(),
                            location: Some(fail.location.to_string()),
                            refinement_hint: None,
                        }),
                        soft_module: data
                            .qualified
                            .get(qual)
                            .is_some_and(|e| e.is_module),
                    });
                }
            }

            // `class G[T]` reopened as `class G` fails both sides with no
            // exception locations, so the reference prints no file clause.
            if entry.decl_type_params.len() > 1 {
                exacts.push(BuildStatus::Exact {
                    error_class: "RBS::GenericParameterMismatchError",
                    member: Some(intern(&format!("::{qual}"))),
                    files: Vec::new(),
                    unresolved: None,
                    soft_module: false,
                });
            }

            // A member redeclared in project signatures, or an overloading
            // reopen with no original. The member spelling is absolute in the
            // reference (`::Foo#x` / `::Foo.x`). Each side validates only its
            // own member table: `def self.x` fails the singleton build alone.
            let member_detail = |key: MemberKey, error_class: &'static str| {
                let (class, name, single) = key;
                let member = intern(&format!(
                    "::{class}{}{name}",
                    if single { "." } else { "#" }
                ));
                BuildStatus::Exact {
                    error_class,
                    member: Some(member),
                    files: member_files(tracking, key),
                    unresolved: None,
                    soft_module: false,
                }
            };
            for &key in &tracking.duplicate_keys {
                if key.0 == qual && key.2 == singleton {
                    if tracking.duplicate_exact_keys.contains(&key) {
                        exacts.push(member_detail(key, "RBS::DuplicatedMethodDefinitionError"));
                    } else {
                        unsupported = true;
                    }
                }
            }
            for &key in &tracking.invalid_overload_keys {
                if key.0 == qual && key.2 == singleton {
                    // `InvalidOverloadMethodError` is constructed with
                    // `kind: :instance` even from the singleton build, so the
                    // reference always spells the member with `#` (probed:
                    // `::Foo#x` for a bad `def self.x: ... | ...`).
                    let (class, name, _single) = key;
                    let member = intern(&format!("::{class}#{name}"));
                    exacts.push(BuildStatus::Exact {
                        error_class: "RBS::InvalidOverloadMethodError",
                        member: Some(member),
                        files: member_files(tracking, key),
                        unresolved: None,
                        soft_module: false,
                    });
                }
            }

            // Explicit superclass clauses, module self-types and
            // `include`/`prepend` are instance-side: `build_instance` walks
            // `instance_ancestors` and never `build_singleton`.
            if !singleton {
                // Multiple distinct resolved targets are a superclass
                // mismatch; one unresolvable target is the missing-superclass
                // failure; a module target is inherit-module.
                if let Some(clauses) = tracking.superclass_clauses.get(qual) {
                    let mut resolved: Vec<&'static str> = Vec::new();
                    for clause in clauses {
                        if let Some(target) =
                            data.resolve_written_ref(clause.written, &clause.ctx)
                        {
                            if !resolved.contains(&target) {
                                resolved.push(target);
                            }
                        }
                    }
                    if resolved.len() > 1 {
                        let mut files: Vec<&'static str> =
                            clauses.iter().map(|c| c.file).collect();
                        files.sort_unstable();
                        files.dedup();
                        exacts.push(BuildStatus::Exact {
                            error_class: "RBS::SuperclassMismatchError",
                            member: Some(intern(&format!("::{qual}"))),
                            files,
                            unresolved: None,
                            soft_module: false,
                        });
                    } else if let Some(clause) = clauses.first() {
                        match data.resolve_written_ref(clause.written, &clause.ctx) {
                            None => {
                                if data.type_name_known(clause.written, &clause.ctx) {
                                    // A declared alias/interface/wrong-kind shape
                                    // is not the missing-name error this slice prints.
                                    unsupported = true;
                                } else {
                                    exacts.push(BuildStatus::Exact {
                                        error_class: "RBS::NoSuperclassFoundError",
                                        member: Some(clause.written),
                                        files: vec![clause.file],
                                        unresolved: None,
                                        soft_module: false,
                                    });
                                }
                            }
                            Some(target)
                                if data
                                    .qualified
                                    .get(target)
                                    .is_some_and(|e| e.is_module) =>
                            {
                                exacts.push(BuildStatus::Exact {
                                    error_class: "RBS::InheritModuleError",
                                    member: None,
                                    files: vec![clause.file],
                                    unresolved: None,
                                    soft_module: false,
                                });
                            }
                            Some(_) => {}
                        }
                    }
                }

                // A module self-type must resolve to a buildable
                // class/module or interface. `self_type_buildable` already
                // models that acceptance; only a wholly undeclared name is
                // the exact NoSelfTypeFoundError.
                if let Some(clauses) = tracking.selftype_clauses.get(qual) {
                    for clause in clauses {
                        if !data.self_type_buildable(clause.written, &clause.ctx) {
                            if data.type_name_known(clause.written, &clause.ctx) {
                                unsupported = true;
                            } else {
                                exacts.push(BuildStatus::Exact {
                                    error_class: "RBS::NoSelfTypeFoundError",
                                    member: Some(clause.written),
                                    files: vec![clause.file],
                                    unresolved: None,
                                    soft_module: false,
                                });
                            }
                        }
                    }
                }
            }

            // Mixins are split by side: `include`/`prepend` are instance-side
            // (`instance_ancestors`), while `extend` is singleton-side
            // (`one_singleton_ancestors`). Only the instance half recurses
            // through mixin and self-type links.
            let mixin_table = if singleton {
                &tracking.extend_clauses
            } else {
                &tracking.mixin_clauses
            };
            if let Some(clauses) = mixin_table.get(qual) {
                for clause in clauses {
                    match data.resolve_written_ref(clause.written, &clause.ctx) {
                        None => {
                            if data
                                .resolve_interface_written_ref(clause.written, &clause.ctx)
                                .is_some()
                            {
                                // Interface mixin: its build success/failure is
                                // decided by the interface-alias pass above.
                            } else if data.type_name_known(clause.written, &clause.ctx) {
                                unsupported = true;
                            } else {
                                exacts.push(BuildStatus::Exact {
                                    error_class: "RBS::NoMixinFoundError",
                                    member: Some(clause.written),
                                    files: vec![clause.file],
                                    unresolved: None,
                                    soft_module: false,
                                });
                            }
                        }
                        Some(target)
                            if data.qualified.get(target).is_some_and(|e| !e.is_module) =>
                        {
                            exacts.push(BuildStatus::Exact {
                                error_class: "RBS::MixinClassError",
                                member: Some(intern(&format!("::{qual}"))),
                                files: vec![clause.file],
                                unresolved: None,
                                soft_module: false,
                            });
                        }
                        Some(_) => {}
                    }
                }
            }

            // rigor-rs#1105: a failure shape this slice detects (for the
            // witnesses) but cannot print.
            if tracking.structural_unsupported.contains(&(qual, singleton)) {
                unsupported = true;
            }

            if unsupported {
                return BuildStatus::Unsupported;
            }
            exacts.into_iter().fold(BuildStatus::Builds, better)
        }

        fn primary_decl_file(
            data: &CoreData,
            tracking: &DefinitionTracking,
            qual: &'static str,
        ) -> Option<&'static str> {
            if !data.qualified_project_sig_classes.contains(qual) {
                return None;
            }
            tracking
                .decl_super_file
                .get(qual)
                .or_else(|| tracking.decl_first_file.get(qual))
                .copied()
        }

        fn instance_status_at(
            data: &CoreData,
            qual: &'static str,
            tracking: &DefinitionTracking,
            memo: &mut HashMap<&'static str, BuildStatus>,
            stack: &mut HashSet<&'static str>,
        ) -> BuildStatus {
            let hard = hard_instance_status_at(data, qual, tracking, memo, stack);
            if matches!(hard, BuildStatus::Builds)
                && tracking.alias_failed_instance.contains(qual)
            {
                return BuildStatus::Unsupported;
            }
            hard
        }

        fn hard_instance_status_at(
            data: &CoreData,
            qual: &'static str,
            tracking: &DefinitionTracking,
            memo: &mut HashMap<&'static str, BuildStatus>,
            stack: &mut HashSet<&'static str>,
        ) -> BuildStatus {
            if let Some(status) = memo.get(&qual) {
                return status.clone();
            }
            if !stack.insert(qual) {
                // `RBS::RecursiveAncestorError` carries no member; its location
                // is the repeated class's `primary_decl` (the first declaration
                // with a superclass, else the first declaration). Only a
                // project-introduced class's primary declaration file is
                // reconstructed exactly; anything else declines the row.
                return match primary_decl_file(data, tracking, qual) {
                    Some(file) => BuildStatus::Exact {
                        error_class: "RBS::RecursiveAncestorError",
                        member: None,
                        files: vec![file],
                        unresolved: None,
                        soft_module: false,
                    },
                    None => BuildStatus::Unsupported,
                };
            }
            let mut status = direct_status(data, qual, tracking, false);
            if matches!(status, BuildStatus::Builds) {
                // A definition build fails with the first failing ancestor's
                // exception. Propagate the tuple unchanged; importantly, its
                // files remain the ancestor declaration's files. The reference
                // recurses superclass, module self-types (including the
                // implicit `Object`), includes, prepends.
                let mut links: Vec<&'static str> = Vec::new();
                if let Some(entry) = data.qualified.get(qual) {
                    if let Some((w, ctx)) = &entry.superclass_written {
                        if let Some(target) = data.resolve_written_ref(w, ctx) {
                            links.push(target);
                        }
                    } else if !entry.is_module && qual != "BasicObject" {
                        if let Some((&object, _)) = data.qualified.get_key_value("Object") {
                            links.push(object);
                        }
                    }
                    if entry.is_module {
                        if entry.self_types_written.is_empty() {
                            if let Some((&object, _)) = data.qualified.get_key_value("Object") {
                                links.push(object);
                            }
                        } else {
                            for (w, ctx) in &entry.self_types_written {
                                let leaf = w.rsplit("::").next().unwrap_or(w);
                                if leaf.starts_with('_') {
                                    continue;
                                }
                                if let Some(target) = data.resolve_written_ref(w, ctx) {
                                    if data.qualified.contains_key(target) {
                                        links.push(target);
                                    }
                                }
                            }
                        }
                    }
                    for (w, ctx) in &entry.includes_written {
                        if let Some(target) = data.resolve_written_ref(w, ctx) {
                            links.push(target);
                        }
                    }
                    for (w, ctx) in &entry.prepends_written {
                        if let Some(target) = data.resolve_written_ref(w, ctx) {
                            links.push(target);
                        }
                    }
                }
                for target in links {
                    let inherited = hard_instance_status_at(data, target, tracking, memo, stack);
                    // A module's OWN NoTypeFoundError (its method signatures)
                    // does not fail an includer: `define_instance` imports its
                    // methods without validating them.
                    if matches!(
                        &inherited,
                        BuildStatus::Exact { soft_module: true, .. }
                    ) {
                        continue;
                    }
                    // An overloading-only module failure is context-dependent
                    // (rigor-rs#1368): `apply_soft_overload_failures` already
                    // added the exact failure for every context that cannot
                    // supply an original, so the blanket ancestor propagation
                    // must not fail a rescued includer/extender.
                    if data
                        .qualified
                        .get(target)
                        .is_some_and(|e| e.overload_soft_instance)
                    {
                        continue;
                    }
                    status = better(status, inherited);
                    // The reference raises on the first failing link and stops
                    // walking: visiting the rest can replace it with a later
                    // failure (and re-walk a root-dependent cycle
                    // exponentially above stacked diamonds).
                    if !matches!(status, BuildStatus::Builds) {
                        break;
                    }
                }
            }
            stack.remove(&qual);
            // A cycle's location is relative to the traversal entry, so its
            // exact tuple must not be shared across roots (the reference's
            // failed builds are never cached either).
            let root_dependent = matches!(
                &status,
                BuildStatus::Exact { error_class, .. }
                    if *error_class == "RBS::RecursiveAncestorError"
            );
            if !root_dependent {
                memo.insert(qual, status.clone());
            }
            status
        }

        /// The singleton-side failure the reference reports for `qual`:
        /// `build_singleton0` calls `build_instance(qual)`, so the instance
        /// failure rides along. When both sides can fail, the reported tuple is
        /// the smaller of the two sides (`report_definition_build_failure`,
        /// `definition_build_detail_order`), except that a class's
        /// instance-ancestor failure always wins because
        /// `build_singleton_definition` walks `instance_ancestors` first for
        /// classes. The singleton-only half is the direct singleton validation
        /// (`extend`, singleton members) on `qual` and every class of its
        /// singleton superclass chain, plus the `instance_ancestors` /
        /// `define_instance` walk of each extended module on that chain. An
        /// extended module's own singleton build is NOT recursed, so its
        /// singleton-only failure stays off the extender and every
        /// includer/self-type link.
        fn singleton_status_at(
            data: &CoreData,
            qual: &'static str,
            tracking: &DefinitionTracking,
            memo: &mut HashMap<&'static str, BuildStatus>,
        ) -> BuildStatus {
            let hard = hard_singleton_status_at(data, qual, tracking, memo);
            if matches!(hard, BuildStatus::Builds)
                && tracking.alias_failed_singleton.contains(qual)
            {
                return BuildStatus::Unsupported;
            }
            hard
        }

        fn hard_singleton_status_at(
            data: &CoreData,
            qual: &'static str,
            tracking: &DefinitionTracking,
            memo: &mut HashMap<&'static str, BuildStatus>,
        ) -> BuildStatus {
            let mut status = hard_instance_status_at(
                data,
                qual,
                tracking,
                memo,
                &mut HashSet::new(),
            );
            let is_module = data.qualified.get(qual).is_some_and(|e| e.is_module);
            let both_sides = match &status {
                BuildStatus::Builds => true,
                BuildStatus::Unsupported => false,
                BuildStatus::Exact { error_class, .. } => {
                    // `NoTypeFoundError` (rigor-rs#1320) is raised by
                    // `validate_type_params` / `validate_type_presence` while
                    // the definition is built, after `instance_ancestors`
                    // succeeded, so like a member failure it does not pre-empt
                    // the singleton side's own failure.
                    *error_class != "RBS::GenericParameterMismatchError"
                        && (is_module
                            || matches!(
                                *error_class,
                                "RBS::DuplicatedMethodDefinitionError"
                                    | "RBS::InvalidOverloadMethodError"
                                    | "RBS::NoTypeFoundError"
                            ))
                }
            };
            if !both_sides {
                return status;
            }
            let instance = std::mem::replace(&mut status, BuildStatus::Builds);
            // Collect the singleton superclass chain (`qual` first, then its
            // superclasses; a module's chain is just itself). The reference's
            // `singleton_ancestors` validates `one_singleton_ancestors` down
            // that chain first, then walks each class's `extend`s from the
            // rootmost ancestor back down to `qual`, raising on the first
            // failure.
            let mut chain: Vec<&'static str> = Vec::new();
            let mut seen = HashSet::new();
            let mut cur = Some(qual);
            while let Some(key) = cur {
                if !seen.insert(key) {
                    break;
                }
                let Some(entry) = data.qualified.get(key) else {
                    break;
                };
                chain.push(key);
                if entry.is_module {
                    break;
                }
                cur = match &entry.superclass_written {
                    Some((w, ctx)) => data.resolve_written_ref(w, ctx),
                    None if key != "BasicObject" => {
                        data.qualified.get_key_value("Object").map(|(&k, _)| k)
                    }
                    None => None,
                };
            }
            // Direct singleton-side validation on each class of the chain,
            // nearest-first (`one_singleton_ancestors` validates down the chain
            // before the superclass's singleton ancestors; duplicate-member
            // ordering against `extend` failures is a known approximation).
            for &key in &chain {
                let direct = direct_status(data, key, tracking, true);
                status = better(status, direct);
                if !matches!(status, BuildStatus::Builds) {
                    return better(instance, status);
                }
            }
            for &key in chain.iter().rev() {
                let Some(entry) = data.qualified.get(key) else {
                    continue;
                };
                for (w, ctx) in &entry.extends_written {
                    if let Some(target) = data.resolve_written_ref(w, ctx) {
                        if data.qualified.get(target).is_some_and(|e| e.is_module) {
                            let inherited = hard_instance_status_at(
                                data,
                                target,
                                tracking,
                                memo,
                                &mut HashSet::new(),
                            );
                            if matches!(
                                &inherited,
                                BuildStatus::Exact { soft_module: true, .. }
                            ) {
                                continue;
                            }
                            if data
                                .qualified
                                .get(target)
                                .is_some_and(|e| e.overload_soft_instance)
                            {
                                continue;
                            }
                            status = better(status, inherited);
                            if !matches!(status, BuildStatus::Builds) {
                                return better(instance, status);
                            }
                        }
                    }
                }
            }
            better(instance, status)
        }

        let mut candidates: HashSet<&'static str> =
            self.qualified_project_sig_classes.iter().copied().collect();
        for key in tracking
            .superclass_clauses
            .keys()
            .chain(tracking.mixin_clauses.keys())
            .chain(tracking.extend_clauses.keys())
            .chain(tracking.selftype_clauses.keys())
        {
            candidates.insert(*key);
        }
        for key in tracking.member_files.keys() {
            candidates.insert(key.0);
        }
        candidates.extend(tracking.structural_unsupported.iter().map(|&(q, _)| q));
        candidates.extend(tracking.unresolved_type_failures.keys().copied());
        candidates.extend(tracking.alias_failed_instance.iter().copied());
        candidates.extend(tracking.alias_failed_singleton.iter().copied());
        candidates.extend(tracking.interface_alias_failures.keys().map(|&(q, _)| q));

        let mut facts = DefinitionBuildFacts::default();
        let mut memo = HashMap::new();
        for qual in candidates {
            match singleton_status_at(self, qual, tracking, &mut memo) {
                BuildStatus::Exact { error_class, member, mut files, unresolved, soft_module: _ } => {
                    files.sort_unstable();
                    files.dedup();
                    facts.failures.insert(
                        qual,
                        DefinitionBuildFailure { class: qual, error_class, member, files, unresolved },
                    );
                }
                BuildStatus::Unsupported => {
                    facts.unclassified.insert(qual);
                }
                BuildStatus::Builds => {}
            }
        }
        facts
    }

    /// The module self-type half of [`Self::project_sig_chain_ok`]: whether
    /// the WRITTEN name resolves to a definition the reference's
    /// `build_instance`/`build_interface` accepts. Resolution follows
    /// `TypeNameResolver` — the (already `use`-applied) spelling's head binds
    /// innermost→outer→root, then each tail segment under the bound
    /// namespace, every segment binding on `has_type_name? ||
    /// aliased_name?` — i.e. `type_names`, which holds both sets. The bound
    /// name is buildable iff it is a class/module (`qualified` ⇒
    /// `define_instance`) or an interface (a `_` leaf ⇒ `define_interface`);
    /// a type alias or missing name fails the reference's build identically.
    ///
    /// The two reference paths the port cannot reproduce stay declines —
    /// failing the gate only ever loses coverage, it can never admit a name
    /// the reference rejected:
    ///
    /// * a bound CLASS/MODULE-ALIAS segment (capitalized leaf in
    ///   `type_names` but not `qualified`) normalizes through an `old_name`
    ///   target the index never records — the reference may land on a
    ///   buildable decl, but the port cannot know; and
    /// * a bound non-namespace segment mid-path (an interface or type
    ///   alias) dead-ends the tail, so the whole written name stays
    ///   unresolved — the reference keeps it relative and `absolute!` reads
    ///   it `::`-rooted, so the ROOT spelling is retried, never the
    ///   intermediate binding.
    fn self_type_buildable(&self, w: &str, ctx: &[&'static str]) -> bool {
        fn leaf_of(n: &str) -> &str {
            n.rsplit("::").next().unwrap_or(n)
        }
        // The reference's `define_instance`/`define_interface` split: a
        // class/module name is buildable iff `class_decls` holds it
        // (`qualified`); a `_`-leaf bound in `type_names` is an interface
        // decl (nothing else may carry `_`); any other bound leaf — a
        // lowercase type alias or a capitalized class/module alias — is not
        // a buildable definition for a self-type.
        let buildable = |k: &str| {
            self.qualified.contains_key(k) || (leaf_of(k).starts_with('_') && self.type_names.contains(k))
        };
        let alias_hop = |k: &str| {
            !self.qualified.contains_key(k)
                && leaf_of(k).chars().next().is_some_and(|c| c.is_uppercase())
        };
        // An unresolvable relative spelling survives written-relative and
        // `absolute!` roots it — the `::w` retry.
        let root = |w: &str| self.type_names.get(w).is_some_and(|&k| buildable(k));

        if let Some(abs) = w.strip_prefix("::") {
            // Absolute names resolve context-free; a failure leaves the
            // name untouched and `absolute!` is a no-op — no retry.
            let mut segs = abs.split("::").peekable();
            let mut cur: Option<&'static str> = None;
            while let Some(seg) = segs.next() {
                let cand = match cur {
                    Some(c) => format!("{c}::{seg}"),
                    None => seg.to_string(),
                };
                match self.type_names.get(cand.as_str()) {
                    Some(&k) if self.qualified.contains_key(k) => cur = Some(k),
                    Some(&k) if alias_hop(k) => return false,
                    Some(&k) => return segs.peek().is_none() && buildable(k),
                    None => return false,
                }
            }
            return cur.is_some_and(|k| self.qualified.contains_key(k));
        }

        let mut segs = w.split("::").peekable();
        let Some(head) = segs.next() else { return false };
        let mut bound: Option<&'static str> = None;
        for cand in ctx
            .iter()
            .rev()
            .map(|s| format!("{s}::{head}"))
            .chain(std::iter::once(head.to_string()))
        {
            if let Some(&k) = self.type_names.get(cand.as_str()) {
                bound = Some(k);
                break;
            }
        }
        let Some(mut cur) = bound else { return root(w) };
        if alias_hop(cur) {
            return false;
        }
        if !self.qualified.contains_key(cur) {
            return if segs.peek().is_none() {
                buildable(cur)
            } else {
                root(w)
            };
        }
        while let Some(seg) = segs.next() {
            let cand = format!("{cur}::{seg}");
            match self.type_names.get(cand.as_str()) {
                Some(&k) if self.qualified.contains_key(k) => cur = k,
                Some(&k) if alias_hop(k) => return false,
                Some(&k) => {
                    return if segs.peek().is_none() {
                        buildable(k)
                    } else {
                        root(w)
                    };
                }
                None => return root(w),
            }
        }
        buildable(cur)
    }

    /// Whether a class/module name the SOURCE INDEX minted could have its
    /// instance definition built by the reference's `build_instance` — the
    /// chain-completeness gate the RBS return arm rides before trusting a
    /// signature's method table:
    ///
    /// * the qualified ancestor chain must be COMPLETE (an unresolvable
    ///   superclass/include/prepend — or a module where a superclass belongs —
    ///   fails the build wholesale in the reference: the definition is `nil`,
    ///   `Dynamic[top]` everywhere); and
    /// * every module self-type on the chain must resolve to a DECLARED name
    ///   (a `module M : Missing` the stub pass deliberately did NOT
    ///   synthesize — `unresolved_referenced_types` never checks self-type
    ///   NAMES — still fails `build_instance`).
    ///
    /// `initialize`/singleton-side names are deliberately NOT part of the
    /// gate (the reference builds those lazily / skips them the same way).
    pub fn project_sig_chain_ok(&self, qname: &str) -> bool {
        let (chain, complete) = self.qualified_ancestors(qname);
        if !complete {
            return false;
        }
        for anc in chain {
            let Some(entry) = self.qualified.get(anc) else {
                return false;
            };
            for (w, ctx) in &entry.self_types_written {
                if !self.self_type_buildable(w, ctx) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether `class_name` takes the QUALIFIED return path — the issue-#168
    /// member names a project signature stores (`::`-anchored or
    /// context-relative) only resolve through the member-context resolver.
    /// Project-sig names always do; any name with a qualified entry does
    /// (rigor-rs#1333, mirroring `class_has_method`), because the short
    /// `classes` map merges every same-leaf declaration and a namespaced core
    /// twin must not leak into a core receiver. The short path remains only
    /// for a short key with no qualified twin.
    fn prefers_qualified_return(&self, class_name: &str) -> bool {
        self.qualified_project_sig_classes.contains(class_name)
            || self.qualified.contains_key(class_name)
    }

    /// The instance ancestor chain for `class_name` together with the
    /// COMPLETENESS bit: `false` when the reference cannot build the instance
    /// definition (an unresolvable superclass/include/prepend, a module
    /// self-type failure, a cycle, or an unbuildable entry).
    fn instance_chain(&self, class_name: &str) -> (Vec<&'static str>, bool) {
        if self.prefers_qualified_return(class_name) {
            self.qualified_ancestors(class_name)
        } else {
            self.ancestors(class_name)
        }
    }

    /// Whether the reference can build `class_name`'s instance RBS definition
    /// — the precondition for its signature answering ahead of the project
    /// body. rigor-rs#1269: an incomplete port walk is not enough by itself
    /// (interfaces and class/module aliases are not resolved by the port's
    /// chain walk but build on the reference); require either a complete walk
    /// or no established build failure.
    pub fn instance_definition_buildable(&self, class_name: &str) -> bool {
        self.instance_chain(class_name).1 || !self.instance_build_known_failed(class_name)
    }

    /// Whether the port has established that the reference cannot build
    /// `class_name`'s instance definition. Deliberately excludes
    /// `definition_build_facts.unclassified`: a plain `include _I` lands there
    /// even though the reference builds the class. rigor-rs#1269.
    fn instance_build_known_failed(&self, class_name: &str) -> bool {
        self.definition_build_facts
            .failures
            .contains_key(class_name)
            || self
                .qualified
                .get(class_name)
                .is_some_and(|e| e.instance_unbuildable)
    }

    /// rigor-rs#1320: whether the receiver's OWN instance definition failed to
    /// build on the reference (a hard-unbuildable entry, or a module kept soft
    /// so its `define_instance` contribution still serves includers). Every
    /// return/arity/overload lookup on that receiver must decline.
    pub fn instance_receiver_failed(&self, class_name: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        self.classes.get(key).is_some_and(|e| e.instance_unbuildable)
            || self.qualified.get(key).is_some_and(|e| e.instance_unbuildable)
    }

    /// Whether `class_name` is a module declaration (short or qualified).
    pub fn receiver_is_module(&self, class_name: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        // Prefer the qualified entry: the short map merges every same-leaf
        // nested twin (`AST::Processor::Mixin` into `Mixin`, `Digest::Instance`
        // into `Instance`) and ORs `is_module`, so a top-level project CLASS
        // colliding with a nested stdlib MODULE would otherwise be treated as
        // a module object and lose `Class#new` (#1383). Fall back to the short
        // map only for a name the qualified registry does not carry (a
        // nested-only short key).
        self.qualified
            .get(key)
            .map(|e| e.is_module)
            .or_else(|| self.classes.get(key).map(|e| e.is_module))
            .unwrap_or(false)
    }

    /// Whether the class object's singleton build depends on an unbuildable
    /// base instance definition. A class object is an instance of `Class`
    /// (a module object of `Module`); when that base definition failed to
    /// build, RBS `build_singleton` raises and every class-level call reads
    /// `Dynamic[top]` (rigor-rs#1347).
    fn singleton_base_failed(&self, receiver_is_module: bool) -> bool {
        let base = if receiver_is_module { "Module" } else { "Class" };
        // rigor-rs#1363: walk the QUALIFIED chain for the top-level base, not
        // the short-name map. The short map merges every same-leaf nested
        // declaration (`Foo::Class`, `Foo::Object`, `Foo::Kernel`) into the
        // core entry, so a failed nested twin would otherwise fail every class
        // object's singleton build. The real top-level failure still declines:
        // `instance_receiver_failed` and the qualified walk both see it.
        self.instance_receiver_failed(base) || !self.qualified_ancestors(base).1
    }

    /// rigor-rs#1347: whether the receiver's OWN singleton definition failed
    /// to build on the reference — its own singleton failure, or a failed
    /// `Class` / `Module` base instance definition (the class object's
    /// singleton build inherits it). Every singleton return/overload/void
    /// lookup and the absence witness must decline on such a receiver.
    pub fn singleton_receiver_failed(&self, class_name: &str) -> bool {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.classes.get(key).is_some_and(|e| e.singleton_unbuildable)
            || self
                .qualified
                .get(key)
                .is_some_and(|e| e.singleton_unbuildable)
        {
            return true;
        }
        self.singleton_base_failed(self.receiver_is_module(class_name))
    }

    /// The `(return class, nilable)` of `class_name#method` for a receiver the
    /// source index typed — [`Self::method_return_nilable`] with the
    /// qualified-preferred routing of [`Self::prefers_qualified_return`]. The
    /// issue-#168 `Foo::Impl` return — a `use`-mapped member name stored
    /// `"::Foo::Impl"` — resolves only through the member contexts this path
    /// reaches.
    pub fn receiver_method_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        if self.prefers_qualified_return(class_name) {
            self.qualified_method_return_core(class_name, method)
        } else {
            self.method_return_nilable(class_name, method)
        }
    }

    /// The TUPLE twin of [`Self::receiver_method_return`], with project-side
    /// shapes RESOLVED element-by-element through the definer's member
    /// contexts — a `use`-mapped or context-relative element name mints the
    /// class resolution arrives at, and an element resolution cannot pin (a
    /// stub, an interface) degrades to `Unknown` rather than sinking the whole
    /// tuple, exactly as the reference's translator yields `Dynamic[top]` for
    /// that slot.
    pub fn receiver_method_tuple_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<Vec<RbsReturnShape>> {
        if self.instance_receiver_failed(class_name) {
            return None;
        }
        if !self.prefers_qualified_return(class_name) {
            return self
                .method_tuple_return(class_name, method)
                .map(<[RbsReturnShape]>::to_vec);
        }
        let (&key, _) = self.qualified.get_key_value(class_name)?;
        let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
        let shapes = self.resolved_tuple(target)?;
        Some(match target.table {
            MethodTable::Interface => {
                self.resolve_interface_return_shapes(target.owner, target.method, shapes)
            }
            _ => self.resolve_return_shapes(target.owner, shapes),
        })
    }

    /// Resolve each `Class` element of a stored tuple shape list through
    /// `definer`'s member contexts; an element that does not resolve becomes
    /// `Unknown` (the reference's `Dynamic[top]` degrade for that slot).
    fn resolve_return_shapes(&self, definer: &str, shapes: &[RbsReturnShape]) -> Vec<RbsReturnShape> {
        shapes
            .iter()
            .map(|s| match s {
                RbsReturnShape::Class(name) => self
                    .resolve_member_type_ref(definer, name)
                    .map(RbsReturnShape::Class)
                    .unwrap_or(RbsReturnShape::Unknown),
                RbsReturnShape::Tuple(inner) => {
                    RbsReturnShape::Tuple(self.resolve_return_shapes(definer, inner))
                }
                RbsReturnShape::Unknown => RbsReturnShape::Unknown,
            })
            .collect()
    }

    fn tuple_shapes_self_resolving_interface(
        &self,
        iface_key: &'static str,
        method: &'static str,
        shapes: &[RbsReturnShape],
    ) -> bool {
        shapes.iter().all(|s| match s {
            RbsReturnShape::Class(name) => {
                self.resolve_interface_member_type_ref(iface_key, method, name) == Some(name)
            }
            RbsReturnShape::Tuple(inner) => {
                self.tuple_shapes_self_resolving_interface(iface_key, method, inner)
            }
            RbsReturnShape::Unknown => true,
        })
    }

    fn resolve_interface_return_shapes(
        &self,
        iface_key: &'static str,
        method: &'static str,
        shapes: &[RbsReturnShape],
    ) -> Vec<RbsReturnShape> {
        let Some(members) = self.interface_members.get(iface_key) else {
            return shapes.iter().map(|_| RbsReturnShape::Unknown).collect();
        };
        let owner = members.owners.get(method).copied().unwrap_or(iface_key);
        let owner_members = self.interface_members.get(owner).unwrap_or(members);
        self.resolve_shapes_in_ctxs(&owner_members.member_ctxs, owner_members.project, shapes)
    }

    fn resolve_shapes_in_ctxs(
        &self,
        ctxs: &[Vec<&'static str>],
        project: bool,
        shapes: &[RbsReturnShape],
    ) -> Vec<RbsReturnShape> {
        shapes
            .iter()
            .map(|s| match s {
                RbsReturnShape::Class(name) => self
                    .resolve_type_ref_in_ctxs(ctxs, project, name)
                    .map(RbsReturnShape::Class)
                    .unwrap_or(RbsReturnShape::Unknown),
                RbsReturnShape::Tuple(inner) => {
                    RbsReturnShape::Tuple(self.resolve_shapes_in_ctxs(ctxs, project, inner))
                }
                RbsReturnShape::Unknown => RbsReturnShape::Unknown,
            })
            .collect()
    }

    /// The singleton (class-method) twin of [`Self::receiver_method_return`]:
    /// `def self.m` on a project-signature class resolves through the same
    /// qualified-preferred path.
    pub fn receiver_singleton_method_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<&'static str> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        if self.prefers_qualified_return(class_name) {
            self.qualified_singleton_method_return(class_name, method, 0)
        } else {
            self.singleton_method_return(class_name, method)
        }
    }

    /// rigor-rs#450: [`Self::receiver_singleton_method_return`] with the nil
    /// bit — `(return class, nilable)`, the singleton twin of
    /// [`Self::receiver_method_return`]. `String?` ⇒ `(String, true)`.
    pub fn receiver_singleton_method_return_nilable(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        // The routing of `receiver_singleton_method_return` →
        // `singleton_method_return` (ADR-0042 Slice 5), flattened.
        if self.prefers_qualified_return(class_name) {
            self.qualified_singleton_method_return_nilable(class_name, method, 0)
        } else {
            self.singleton_method_return_nilable_inner(class_name, method, 0)
        }
    }

    /// The singleton-tuple twin of [`Self::receiver_method_tuple_return`].
    pub fn receiver_singleton_tuple_return(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<Vec<RbsReturnShape>> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        if !self.prefers_qualified_return(class_name) {
            return self
                .singleton_method_tuple_return(class_name, method)
                .map(<[RbsReturnShape]>::to_vec);
        }
        self.qualified.get(class_name)?;
        let state = match self.resolve_singleton_state(class_name, method) {
            SingletonStateOutcome::Found(state) => state,
            _ => return None,
        };
        if state.continued {
            return Self::overloads_tuple_return(&state.overloads);
        }
        let target = state.target;
        let shapes = self.target_tuple_returns(&target)?;
        Some(match target.kind {
            SingletonLayerKind::Interface => {
                self.resolve_interface_return_shapes(target.entry, target.method, shapes)
            }
            _ => self.resolve_return_shapes(target.entry, shapes),
        })
    }

    /// Issue #168: the qualified (and short) class names project `sig/`
    /// introduced — the set the source registry pre-registers so an RBS
    /// return naming one can mint its `Nominal`. Project-sig provenance is
    /// what the dispatch gates (`is_qualified_project_sig_class`) key on, so
    /// synthesized stubs are deliberately NOT here.
    pub fn project_sig_declared_names(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = self
            .project_sig_classes
            .iter()
            .chain(&self.qualified_project_sig_classes)
            .copied()
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Issue #168: the SYNTHESIZED (module/class) stub names — registered for
    /// `Nominal` identity but never flagged declaration-only: a stub receiver
    /// is `Dynamic[top]` in the reference (`try_synthesized_stub_type`), so
    /// the undefined-method gates must stay silent on it.
    pub fn synthesized_stub_names(&self) -> Vec<&'static str> {
        self.synthesized_type_names.iter().copied().collect()
    }

    /// Resolve a method's arity envelope over the ancestor chain (first defining
    /// ancestor wins), resolving through `alias` definitions. `None` if the
    /// method is unknown on the chain — OR if it is known but its envelope is
    /// UNMODELLED (see [`ArityEnvelope`]: a required keyword or trailing
    /// positional in any overload). The two collapse to the same answer on
    /// purpose: both mean "do not arity-check this call", which is exactly what
    /// the reference's `compute_arity_envelope` returning nil means.
    pub fn method_arity(&self, class_name: &str, method: &str) -> Option<Arity> {
        // rigor-rs#482: an unbuildable instance definition has no known
        // surface at all on the reference, inherited members included
        // (`"s".frozen?(1)` on an unbuildable `String` is silent).
        let unbuildable = |e: &ClassEntry| e.instance_unbuildable;
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.classes.get(class_name).is_some_and(unbuildable)
            || self.qualified.get(qkey).is_some_and(unbuildable)
        {
            return None;
        }
        if self.qualified.contains_key(qkey) {
            let (&key, _) = self.qualified.get_key_value(qkey)?;
            let target = self.resolve_method_on_key(MethodTable::Qualified, key, method)?;
            // rigor-rs#1390: same merged list `singleton_method_arity` uses.
            // The declaring layer's own envelope (`expected 2`) is not the
            // continued definition's (`expected 1..2`).
            if self.target_is_overloading_only_method(target) {
                if let InstanceStateOutcome::Found(state) =
                    self.resolve_instance_state(key, method)
                {
                    return Self::overloads_arity(&state.overloads);
                }
            }
            return self.resolved_slot(target).and_then(|(_, arity, _)| arity);
        }
        let (chain, _) = self.ancestors(class_name);
        if self.chain_has_unbuildable(class_name, &chain) {
            return None;
        }
        let target = match self.classes.get_key_value(class_name) {
            Some((&key, _)) => self.resolve_method_on_key(MethodTable::Short, key, method),
            None => self.resolve_method_on_chain(MethodTable::Short, &chain, method),
        }?;
        self.resolved_slot(target).and_then(|(_, arity, _)| arity)
    }

    /// The arity envelope of the CLASS method `class_name.method` over the
    /// merged chronological singleton layers (rigor-rs#1368), including
    /// continued overloading-only declarations. `None` when unknown or
    /// ineligible — same conservative contract as [`Self::method_arity`].
    pub fn singleton_method_arity(&self, class_name: &str, method: &str) -> Option<Arity> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        if !self.qualified.contains_key(qkey) {
            return None;
        }
        match self.resolve_singleton_state(qkey, method) {
            SingletonStateOutcome::Found(state) if state.continued => {
                Self::overloads_arity(&state.overloads)
            }
            SingletonStateOutcome::Found(state) => {
                self.target_method_slot(&state.target).and_then(|(_, arity, _)| arity)
            }
            _ => None,
        }
    }

    /// rigor-rs#1105: whether the instance chain of `class_name` passes
    /// through a class whose instance definition the reference cannot build.
    /// The reference fails the descendant's build with it (`Dynamic[top]`), so
    /// a member signature found further up the chain must not answer for the
    /// receiver: the unbuildable class's own (blanked) override would
    /// otherwise fall through to its superclass's signature. A `def_nil`
    /// ancestor (the param-mismatch family) keeps descendants buildable, as in
    /// [`Self::collect`].
    fn chain_has_unbuildable(&self, class_name: &str, chain: &[&'static str]) -> bool {
        let receiver = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.qualified.get(receiver).is_some_and(|e| e.instance_unbuildable) {
            return true;
        }
        chain.iter().any(|&k| {
            self.classes.get(k).is_some_and(|e| {
                e.instance_unbuildable && (!e.instance_def_nil || k == receiver)
            })
        })
    }

    // -- ATM shared-substrate accessors (Slice 1, retention only) --------------
    //
    // These expose the per-overload param shapes + type-alias / interface tables
    // the ingestion now retains. They are wired into NO consumer yet — Slice 2
    // builds the argument-compatibility walk on top and Slice 3 the rule. The
    // slice is output-inert by contract (a ZERO diagnostic-diff gate), so these
    // exist solely to be unit-tested and consumed later.

    /// The per-overload positional-parameter shapes of `class_name#method`,
    /// resolved over the flattened ancestor chain (first defining ancestor wins)
    /// through instance `alias`es — the ATM-substrate twin of [`Self::method_arity`],
    /// but per-overload and per-parameter rather than a merged envelope. `None`
    /// when the method is unknown on the chain (or carries no retained overloads,
    /// which for a real method definition cannot happen — every instance def
    /// records at least one). Each entry is one RBS overload in declaration order.
    pub fn method_overloads(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.qualified.contains_key(qkey) {
            return self.qualified_method_overloads(qkey, method);
        }
        let (chain, _) = self.ancestors(class_name);
        if self.chain_has_unbuildable(class_name, &chain) {
            return None;
        }
        let target = match self.classes.get_key_value(class_name) {
            Some((&key, _)) => self.resolve_method_on_key(MethodTable::Short, key, method),
            None => self.resolve_method_on_chain(MethodTable::Short, &chain, method),
        }?;
        self.resolved_overloads(target).map(<[OverloadSignature]>::to_vec)
    }

    /// Whether the resolved instance method carries the rbs-inline
    /// `%a{rigor:v1:inferred-signature}` annotation (upstream #991).
    pub fn method_has_inferred_signature(&self, class_name: &str, method: &str) -> bool {
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        let target = if let Some((&key, _)) = self.qualified.get_key_value(qkey) {
            self.resolve_method_on_key(MethodTable::Qualified, key, method)
        } else if let Some((&key, _)) = self.classes.get_key_value(class_name) {
            self.resolve_method_on_key(MethodTable::Short, key, method)
        } else {
            let (chain, _) = self.ancestors(class_name);
            self.resolve_method_on_chain(MethodTable::Short, &chain, method)
        };
        target
            .and_then(|t| self.resolved_overloads(t))
            .is_some_and(|overloads| overloads.iter().any(|ov| ov.inferred_signature))
    }

    /// Whether every overload of `class_name#method` carries `%a{pure}`
    /// (ChainReadStability.declared_pure?, #3807). False when absent or empty.
    pub fn method_all_overloads_pure(&self, class_name: &str, method: &str) -> bool {
        self.method_overloads(class_name, method)
            .is_some_and(|overloads| !overloads.is_empty() && overloads.iter().all(|ov| ov.pure_annotation))
    }

    /// The per-overload positional-parameter shapes of the CLASS METHOD
    /// `class_name.method` (`CGI.parse`, `Base64.decode64`), resolved down the
    /// singleton superclass chain — the class-method twin of
    /// [`Self::method_overloads`]. `None` when no ancestor on the singleton chain
    /// records overloads for `method`. Consumed by `call.argument-type-mismatch`
    /// on a `Type::Singleton` receiver.
    pub fn singleton_method_overloads(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        let qkey = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.qualified.contains_key(qkey) {
            return self.qualified_singleton_method_overloads(qkey, method);
        }
        // The singleton class inherits down the SUPERCLASS chain (not the
        // include/ancestor chain). Gather it, then take the first ancestor whose
        // own singleton-overload table records `method`.
        let mut cur = Some(class_name);
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else {
                break;
            };
            if !seen.insert(key) {
                break; // cycle guard
            }
            // rigor-rs#1105: an unbuildable singleton definition (the class's
            // own, or one its build reaches) reads `Dynamic[top]` on the
            // reference; its blanked table must not fall through to a
            // superclass's signature. A `def_nil` superclass keeps the
            // descendant buildable.
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return None;
            }
            if let Some(ov) = entry.singleton_method_overloads.get(method) {
                return Some(ov.clone());
            }
            cur = entry.superclass;
        }

        // A class object is itself an instance of `Class` (a module object of
        // `Module`), so after the class's own singleton surface the ATM lookup
        // falls through to that base INSTANCE surface — `String.method_defined?`
        // reads `Module#method_defined?` here (rigor-rs#812). The fallback is
        // admitted only when the own singleton surface is complete and does not
        // otherwise declare the method: an `extend`ed module, singleton alias,
        // or attr-generated method may sit between the own chain and the base
        // surface in Ruby's lookup order, and guessing past it can invert the
        // zero-FP side.
        let (found_on_own_surface, own_surface_complete) = self.singleton_lookup(class_name, method);
        if found_on_own_surface || !own_surface_complete {
            return None;
        }
        let is_module = self.classes.get(class_name).is_some_and(|e| e.is_module);
        self.base_singleton_method_overloads(is_module, method)
    }

    /// The base-instance overloads a class or module object sees as an object:
    /// `Class` for a class object, `Module` for a module object (Ruby's
    /// `String.class == Class`, `Math.class == Module`). `method_overloads`
    /// then walks the ordinary instance ancestry (`Class < Module < Object`,
    /// or `Module < Object`). `None` on the substrate's own conservative
    /// declines — never a guess.
    fn base_singleton_method_overloads(
        &self,
        receiver_is_module: bool,
        method: &str,
    ) -> Option<Vec<OverloadSignature>> {
        let base = if receiver_is_module { "Module" } else { "Class" };
        self.method_overloads(base, method)
    }

    /// The truthiness of a retained RBS return shape, for a caller that
    /// resolved a method but could not intern its shape as a carrier
    /// (`Method` / `UnboundMethod` / `Refinement` have no `ClassId` in the
    /// port's tiny core id table). `Some(true)`/`Some(false)` are the
    /// reference translator's static-evidence truthiness; `None` is unknown.
    pub fn constant_shape_truthiness(&self, shape: &RbsConstantShape) -> Option<bool> {
        self.shape_evidence(shape, &[]).truthiness()
    }

    /// Whether RBS gives the class object `class_name` a `method_missing`
    /// from a non-universal owner (its own singleton, a superclass's singleton
    /// or an extended module's instance surface). The reference's
    /// `RbsReceiverSurface.rbs_missing_hook?` for `:singleton` ignores the
    /// universal `Object` / `Kernel` / `BasicObject` / `Module` / `Class`
    /// owners: only a project or gem signature declaring one elsewhere opens
    /// the singleton surface.
    pub fn singleton_missing_hook_declared(&self, class_name: &str) -> bool {
        const UNIVERSAL: [&str; 5] = ["Object", "Kernel", "BasicObject", "Module", "Class"];
        if self.singleton_receiver_failed(class_name) {
            return false;
        }
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.qualified.contains_key(key) {
            let (layers, complete) = self.qualified_singleton_layers(key);
            if !complete {
                return false;
            }
            let mut visits = HashSet::new();
            let base_key = if self.receiver_is_module(key) {
                "Module"
            } else {
                "Class"
            };
            return matches!(
                self.resolve_singleton_state_in_prefix(
                    &layers,
                    layers.len(),
                    "method_missing",
                    base_key,
                    &mut visits,
                ),
                SingletonStateOutcome::Found(state)
                    if !UNIVERSAL.contains(&state.target.entry)
            );
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&k, entry)) = self.classes.get_key_value(name) else {
                return false;
            };
            if !seen.insert(k) {
                return false;
            }
            if entry.singleton_methods.contains_key("method_missing") {
                return !UNIVERSAL.contains(&k);
            }
            for &module in &entry.extends {
                if let Some(me) = self.classes.get(module) {
                    if me.methods.contains_key("method_missing")
                        || me.aliases.contains_key("method_missing")
                    {
                        return !UNIVERSAL.contains(&module);
                    }
                }
            }
            cur = entry.superclass;
        }
        false
    }

    /// The RBS return shape of an inherited base-instance method (`Class` ->
    /// `Module` -> `Object` -> `Kernel` -> `BasicObject`, or `Module` ->
    /// `Object` -> ... for a module object) called on the class object
    /// `class_name`. The receiver's own singleton surface wins first: a
    /// singleton method, extended module, alias or attribute on the class (or
    /// its superclass chain) stops the fallback, and an incomplete own surface
    /// declines. Overloads are selected by the call's arity/block/argument
    /// classes with the same `select_overloads_for_shape` the instance return
    /// path uses, and their return shapes are joined. `self`/`instance` stay
    /// symbolic here; the caller substitutes the receiver's class object
    /// context (`intern_method_return_shape_for_receiver`).
    #[allow(clippy::too_many_arguments)]
    pub fn singleton_base_method_return_shape(
        &self,
        class_name: &str,
        receiver_is_module: bool,
        method: &str,
        arg_count: Option<usize>,
        has_block: bool,
        arg_classes: Option<&[&str]>,
        arg_shapes: Option<&[RbsConstantShape]>,
    ) -> Option<RbsConstantShape> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        let base = if receiver_is_module { "Module" } else { "Class" };
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        let known = self.qualified.contains_key(key) || self.classes.contains_key(key);
        if known {
            if self.qualified.contains_key(key) {
                let (layers, complete) = self.qualified_singleton_layers(key);
                if !complete {
                    return None;
                }
                let mut visits = HashSet::new();
                // Anything except `Absent` (a found method, an overloading
                // continuation, or an invalid build) stops the base fallback.
                if !matches!(
                    self.resolve_singleton_state_in_prefix(
                        &layers,
                        layers.len(),
                        method,
                        base,
                        &mut visits,
                    ),
                    SingletonStateOutcome::Absent
                ) {
                    return None;
                }
            } else {
                let (found, complete) = self.singleton_lookup(key, method);
                if found || !complete {
                    return None;
                }
            }
        }
        // A private base-instance method (`Kernel#select`, `puts`, `sleep`,
        // `format`, …) is not callable with an explicit receiver on a class
        // object: Ruby raises `NoMethodError: private method`, and the
        // reference keeps the call `Dynamic[top]`. Resolving its RBS return
        // here minted a bogus carrier (`Account.select(...)` typed
        // `Array[String]` from `Kernel#select`) and witnessed the next chain
        // call on real Rails code.
        if self
            .instance_declaration(base, method)
            .is_some_and(|(_, private)| private)
        {
            return None;
        }
        let overloads = self.method_overloads(base, method)?;
        // Receiver affinity reads the class object's own class (`Integer`),
        // not the base the method was declared on (`Class`). The reference's
        // `self_type` for this dispatch is `Singleton[class_name]`, so a
        // no-match fallback prefers `(Integer) -> Integer` over `() -> String`
        // (rigor-rs#1395).
        let selected = self.select_overloads_for_shape(
            class_name,
            &overloads,
            arg_count,
            has_block,
            arg_classes,
            arg_shapes,
            false,
        );
        if selected.is_empty() {
            return None;
        }
        if selected.iter().any(|ov| ov.return_override) {
            return None;
        }
        Some(RbsConstantShape::union_of(
            selected.iter().map(|ov| ov.return_shape.clone()),
        ))
    }

    /// The declared type-parameter names of `class_name` in order
    /// (`Array` ⇒ `["E"]`, `Hash` ⇒ `["K", "V"]`), read from the qualified
    /// registry so nested-twin short-key collisions cannot mix unrelated
    /// declarations. `None` when the class is unknown or non-generic — the
    /// same decline a missing substitution produces downstream.
    pub fn class_type_param_names(&self, class_name: &str) -> Option<&[&'static str]> {
        let key = class_name.strip_prefix("::").unwrap_or(class_name);
        self.qualified
            .get(key)
            .map(|entry| entry.type_param_names.as_slice())
            .filter(|names| !names.is_empty())
    }

    /// The right-hand side of a `type` alias, one level deep, or `None` if the
    /// alias is unknown. The RHS is RAW: an alias reference INSIDE it stays an
    /// [`RetainedParamType::Alias`] leaf (not expanded). Bounded expansion with a
    /// cycle cap is Slice 2's job — because the RHS is stored one level deep,
    /// ingestion itself can never recurse, so a self- or mutually-referential
    /// alias (`type a = a`) is retained without any risk of a build-time loop.
    pub fn resolve_type_alias(&self, name: &str) -> Option<&RetainedParamType> {
        let key = name.strip_prefix("::").unwrap_or(name);
        self.type_alias_defs.get(key)
    }

    /// The declared type-parameter names of a `type` alias (`type range[T] =
    /// ...` ⇒ `["T"]`), or `None` if the alias is unknown. A generic alias USE
    /// (`range[int]`) substitutes these positionally with its own type
    /// arguments — the reference `expand_alias2(name, args)` semantics — which
    /// the translated-describe label applies before rendering the expansion.
    pub fn type_alias_params(&self, name: &str) -> Option<&[&'static str]> {
        let key = name.strip_prefix("::").unwrap_or(name);
        self.type_alias_params.get(key).map(|v| v.as_slice())
    }

    /// The method names required by an `interface`, flattened over its included
    /// interfaces, or `None` if the interface is unknown or its include graph
    /// cannot be built (a cycle or missing include, where the reference's
    /// `build_interface` raises).
    pub fn interface_methods(&self, name: &str) -> Option<&[&'static str]> {
        self.interface_method_names
            .get(name.strip_prefix("::").unwrap_or(name))
            .map(|v| v.as_slice())
    }

    /// Issue #1522 (upstream #3597) — whether `name` is a project-authored
    /// interface: every declaration of it came from a file under the project's
    /// configured `signature_paths:` (never a collection gem directory, a
    /// bundled or plugin signature, or an inline RBS buffer the port declines).
    pub fn project_authored_interface(&self, name: &str) -> bool {
        self.project_authored_interfaces
            .contains(name.strip_prefix("::").unwrap_or(name))
    }

    // -- ATM shared-substrate acceptance walk (Slice 2) ------------------------
    //
    // The two argument-compatibility predicates the `call.argument-type-mismatch`
    // rule (Slice 3, not yet wired) decides each parameter with. Both are
    // faithful ports of the reference (`check_rules.rb:2085-2103` /
    // `2157-2213`) with one substitution: the reference hands a translated
    // `ClassInstance` to its acceptance engine (`Inference::Acceptance.accepts`,
    // gradual — refutes only on a proven rejection), where rigor-rs decides the
    // same question with [`Self::class_ordering`] (a `Disjoint` verdict IS the
    // proven rejection; `Superclass`/`Unknown`/`Equal`/`Subclass` all admit).
    // Conservative-TRUE throughout: any shape we cannot decide admits, so the
    // rule never fires on uncertainty. Read by NO consumer in this slice.

    /// Depth cap on bounded `Alias` expansion (defense in depth — Slice 1 stores
    /// each alias RHS one level deep, so ingestion itself cannot loop, but a
    /// mutually-referential alias chain (`type a = b`, `type b = a`) could spin
    /// here without a guard). At exhaustion we admit (conservative true).
    const ALIAS_EXPANSION_CAP: usize = 8;

    /// Does this RBS parameter type admit a `nil` argument? A faithful port of
    /// the reference `rbs_type_admits_nil?` (`check_rules.rb:2085-2103`):
    /// conservative-TRUE by default, so the caller (the nil channel) fires only
    /// on a param that PROVABLY rejects nil.
    ///
    /// - `ClassInstance(name)` ⇒ nil is admitted iff `name` is in the closed
    ///   `NIL_COMPATIBLE` set (`NilClass`/`Object`/`BasicObject`/`Kernel`); a
    ///   concrete class like `String` rejects nil (returns `false`).
    /// - `Alias` ⇒ bounded expansion; an unresolvable alias admits.
    /// - `Interface` ⇒ admitted iff every required method exists on `NilClass`
    ///   (so `_ToStr`/`_ToInt` reject — `NilClass` has no `to_str`/`to_int` —
    ///   while a hypothetical `_ToS` admits, `NilClass#to_s` exists); an
    ///   unresolvable / empty interface admits.
    /// - `Union` ⇒ ANY member admitting admits.
    /// - `Optional` ⇒ `T?` always admits (it explicitly includes nil).
    /// - `Variable` / `Tuple` / `Other` ⇒ every remaining shape (the
    ///   reference's `else`: bases incl. `nil`/`bool`/`void`/`self`/`top`/
    ///   `untyped`, type variables, literals, tuples, records, procs,
    ///   intersections) admits conservatively.
    pub fn param_admits_nil(&self, t: &RetainedParamType) -> bool {
        self.param_admits_nil_depth(t, 0)
    }

    fn param_admits_nil_depth(&self, t: &RetainedParamType, depth: usize) -> bool {
        match t {
            RetainedParamType::ClassInstance(name, _) => {
                let bare = name.strip_prefix("::").unwrap_or(name);
                NIL_COMPATIBLE_CLASS_NAMES.contains(&bare)
            }
            RetainedParamType::Alias(name, _) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return true;
                }
                match self.resolve_type_alias(name) {
                    // `resolve_type_alias` borrows `self`; clone the small RHS
                    // tag so the recursive `&self` call is not aliased.
                    Some(rhs) => self.param_admits_nil_depth(&rhs.clone(), depth + 1),
                    None => true,
                }
            }
            RetainedParamType::Interface(name, _) => self.interface_admits_nil(name),
            RetainedParamType::Union(members) => {
                members.iter().any(|m| self.param_admits_nil_depth(m, depth))
            }
            RetainedParamType::Literal(scalar) => {
                matches!(scalar, rigor_types::Scalar::Nil)
            }
            RetainedParamType::Optional(_)
            | RetainedParamType::Intersection(_)
            | RetainedParamType::Variable(_)
            | RetainedParamType::Tuple(_)
            | RetainedParamType::Bool
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_)
            | RetainedParamType::Other(_) => true,
        }
    }

    /// An interface parameter admits nil iff `NilClass` implements every method
    /// it requires (the reference `interface_admits_nil?`). An unknown or empty
    /// interface admits (conservative). Uses [`Self::class_has_method`] on
    /// `NilClass`, whose zero-false-positive contract already assumes-present on
    /// an incomplete chain — so absence is witnessed only when `NilClass`'s chain
    /// is fully loaded and genuinely lacks the method.
    fn interface_admits_nil(&self, name: &str) -> bool {
        match self.interface_methods(name) {
            Some(methods) if !methods.is_empty() => {
                methods.iter().all(|m| self.class_has_method("NilClass", m))
            }
            // Unknown or empty interface admits conservatively.
            _ => true,
        }
    }

    /// Upstream v0.4.2 (#1662): the RBS-declared type of instance variable
    /// `ivar` on `class_name` — an `@x: T` member or an `attr_*` slot, own
    /// (qualified entry first) or on an ancestor. An attribute whose `(@ivar)`
    /// the port does not resolve answers `Other` (admits everything).
    pub fn ivar_declared_type(&self, class_name: &str, ivar: &str) -> Option<RetainedParamType> {
        let pick = |e: &ClassEntry| {
            e.ivar_types
                .get(ivar)
                .or_else(|| e.ivar_types.get("*"))
                .cloned()
        };
        if let Some(t) = self.qualified.get(class_name).and_then(pick) {
            return Some(t);
        }
        let short = class_name.rsplit("::").next().unwrap_or(class_name);
        if !self.classes.contains_key(short) {
            return None;
        }
        let (chain, _) = self.ancestors(short);
        chain.iter().find_map(|a| self.classes.get(a).and_then(pick))
    }

    /// Does this RBS parameter type accept a (non-nil) argument of class
    /// `arg_class`? A faithful port of the reference `rbs_type_accepts_arg?`
    /// (`check_rules.rb:2157-2213`): conservative-TRUE by default, so the caller
    /// (the non-nil channel) fires only on a param that PROVABLY rejects the
    /// argument's class.
    ///
    /// - `ClassInstance(name)` ⇒ decided by [`Self::class_ordering`]`(arg_class,
    ///   name)`: `Equal`/`Subclass` (the arg is the param class or a descendant)
    ///   and `Unknown` (either class unloaded) accept; `Disjoint`/`Superclass`
    ///   reject — BUT only when the argument class resolves in the reference's
    ///   host process (`resolve_class` inside `class_subtype_result`, #382): a
    ///   sig-only, project-source or vendored-but-unloaded class is a `maybe`,
    ///   so [`host_resolvable_class`] gates the proven `no`.
    /// - `Alias` ⇒ bounded expansion; an unresolvable alias accepts.
    /// - `Interface` ⇒ accepted iff `arg_class` implements every required method
    ///   (mirror of [`Self::interface_admits_nil`], asking the arg class); an
    ///   unresolvable / empty interface, or an arg class not RBS-known, accepts.
    /// - `Union` ⇒ ANY member accepting accepts.
    /// - `Optional` / `Variable` / `Tuple` / `Other` ⇒ accept conservatively
    ///   (the reference `else`).
    pub fn param_accepts_arg_class(&self, t: &RetainedParamType, arg_class: &str) -> bool {
        self.param_accepts_arg_class_depth(t, arg_class, 0)
    }

    /// The name-keyed twin of [`Self::param_accepts_arg_class`]'s
    /// `ClassInstance` arm: does a parameter naming `param_name` accept a
    /// non-nil argument of class `arg_class`? Used by the translated
    /// single-overload acceptance walk, where the class head is already
    /// expanded out of its alias (rigor-rs#812).
    pub fn param_name_accepts_arg_class(&self, param_name: &str, arg_class: &str) -> bool {
        match self.param_accepts_ordering(arg_class, param_name) {
            ClassOrdering::Disjoint | ClassOrdering::Superclass => {
                !host_resolvable_class(arg_class)
            }
            ClassOrdering::Equal | ClassOrdering::Subclass | ClassOrdering::Unknown => true,
        }
    }

    fn param_accepts_arg_class_depth(
        &self,
        t: &RetainedParamType,
        arg_class: &str,
        depth: usize,
    ) -> bool {
        match t {
            RetainedParamType::ClassInstance(name, _) => {
                match self.param_accepts_ordering(arg_class, name) {
                    // A proven `no` in the reference's `class_subtype_result`
                    // (acceptance.rb) requires the ARGUMENT's class to resolve
                    // against the host process (`resolve_class` → `const_get`,
                    // no autoload): a sig-only, project-source or vendored-but-
                    // unloaded class answers `maybe`, so it can never carry a
                    // rejection. `Superclass` rejects for the same reason as
                    // `Disjoint` — `actual <= target` is false either way.
                    ClassOrdering::Disjoint | ClassOrdering::Superclass => {
                        !host_resolvable_class(arg_class)
                    }
                    ClassOrdering::Equal | ClassOrdering::Subclass | ClassOrdering::Unknown => true,
                }
            }
            RetainedParamType::Alias(name, _) => {
                if depth >= Self::ALIAS_EXPANSION_CAP {
                    return true;
                }
                match self.resolve_type_alias(name) {
                    Some(rhs) => {
                        self.param_accepts_arg_class_depth(&rhs.clone(), arg_class, depth + 1)
                    }
                    None => true,
                }
            }
            RetainedParamType::Interface(name, _) => self.interface_accepts_arg(name, arg_class),
            RetainedParamType::Union(members) => members
                .iter()
                .any(|m| self.param_accepts_arg_class_depth(m, arg_class, depth)),
            RetainedParamType::Literal(_) => true,
            RetainedParamType::Optional(_)
            | RetainedParamType::Intersection(_)
            | RetainedParamType::Variable(_)
            | RetainedParamType::Tuple(_)
            | RetainedParamType::Bool
            | RetainedParamType::Singleton(_)
            | RetainedParamType::Record(_)
            | RetainedParamType::Proc(_)
            | RetainedParamType::Other(_) => true,
        }
    }

    /// The `arg <=> param` ordering `param_accepts_arg_class` consults — the
    /// reference `class_subtype_result` (`acceptance.rb`), which resolves BOTH
    /// names against the HOST process (`resolve_class`: `const_get`, no
    /// autoload) and answers `actual <= target` on the live ancestry. A
    /// genuinely TOP-LEVEL param defers to [`Self::class_ordering`]
    /// (rigor-rs#672's leaf-collision rule); a nested / qualified param name —
    /// `Outer::Inner`, `Thread::Backtrace::Location` — is answered here from
    /// `HOST_RESOLVABLE_CLASSES` (the generated host mirror) plus the RBS
    /// ancestor chains (rigor-rs#383):
    ///
    /// * equal spellings ⇒ `Equal` — after `::`-stripping AND leaf→unambiguous-
    ///   qualified normalisation, because `Mutex` and `Thread::Mutex` name ONE
    ///   host class (and a written-bare param the oracle's env resolves to the
    ///   qualified decl);
    /// * `arg`'s ancestor chain containing the param name ⇒ `Subclass`
    ///   (`actual <= target`, or `subtype_result_via_ancestors`'s `yes`);
    /// * `arg` host-resolvable ⇒ the verdict moves OFF the RBS chains onto
    ///   the host mirror (rigor-rs#809): `resolve_class` answers on the live
    ///   process, so host aliases the RBS models as distinct classes
    ///   (`Errno::EWOULDBLOCK` IS `Errno::EAGAIN`, `Mutex` IS `Thread::Mutex`)
    ///   and host ancestry the RBS writes differently (`Gem::MissingSpecError`
    ///   < `Gem::LoadError`, `Random` includes `Random::Base`/`Formatter`)
    ///   both bend to the generated `HOST_CLASSES` table — canonical identity
    ///   or `<=` when both resolve, the actual's ancestor-name list when only
    ///   it resolves (`subtype_result_via_ancestors`); an incomplete chain or
    ///   an unresolvable arg ⇒ `Unknown` (`maybe` → admit).
    fn param_accepts_ordering(&self, arg_class: &str, param_name: &str) -> ClassOrdering {
        let a = arg_class.strip_prefix("::").unwrap_or(arg_class);
        let p = param_name.strip_prefix("::").unwrap_or(param_name);
        if a == p {
            return ClassOrdering::Equal;
        }
        // rigor-rs#809: when the ARGUMENT name resolves in the oracle's host
        // process, `class_subtype_result` never consults RBS — it answers
        // `actual <= target` on the LIVE hierarchy. The mirror decides every
        // param shape — top-level and qualified alike — so it runs ahead of
        // the `toplevel_classes` deferral.
        if let Some(ordering) = Self::host_ordering(a, p) {
            return ordering;
        }
        if self.toplevel_classes.contains(p) {
            return self.class_ordering(arg_class, param_name);
        }
        // Normalise leaf spellings through the unambiguous short→qualified
        // map: `Mutex` and `Thread::Mutex` name ONE host class, and the
        // oracle's env resolves a written `Mutex` to the qualified decl.
        let a = self.resolve_short_unambiguous(a).map_or(a, |q| q);
        let p = self.resolve_short_unambiguous(p).map_or(p, |q| q);
        if a == p {
            return ClassOrdering::Equal;
        }
        // A leaf that normalised onto a host-visible qualified name still
        // answers from the live hierarchy before the RBS chains.
        if let Some(ordering) = Self::host_ordering(a, p) {
            return ordering;
        }
        // A param head the qualified registry does not hold is `maybe` — the
        // stub gate declines it upstream, so reaching here only via a direct
        // call must stay conservative (the pre-#383 `Unknown`).
        if !self.qualified.contains_key(p) {
            return ClassOrdering::Unknown;
        }
        // Reaching here means `a` does NOT host-resolve under either spelling
        // (the host mirror above returns for every resolvable arg), so a
        // `Disjoint` here could never fire — the caller's
        // `!host_resolvable_class` gate declines it — and the only answers
        // left are the accept-side `Subclass` witness and the conservative
        // `maybe`.
        let (chain, _) = if self.qualified.contains_key(a) {
            self.qualified_ancestors(a)
        } else {
            self.ancestors(a)
        };
        if chain.contains(&p) {
            return ClassOrdering::Subclass;
        }
        ClassOrdering::Unknown
    }

    /// The `arg <=> param` ordering [`Self::param_accepts_arg_class`]
    /// consults — the reference `class_subtype_result` (`acceptance.rb`),
    /// host-mirror first with the RBS chains behind it. Exposed for
    /// overload-selection consumers (rigor-rs#775's receiver-affinity sort,
    /// the reference's `ReceiverAffinity.class_in_ancestry?`).
    pub fn param_arg_ordering(&self, arg_class: &str, param_name: &str) -> ClassOrdering {
        self.param_accepts_ordering(arg_class, param_name)
    }

    /// rigor-rs#775 — the reference `ProvenOverload` `disjoint_param?` leaf
    /// (`proven_overload.rb`): `param_name` is a plain declared CLASS — an
    /// RBS `module` or a synthesized stub proves nothing — and BOTH class
    /// orderings call it disjoint from `arg_class`: the host-mirror one
    /// (`environment.class_ordering`, `resolve_class` on the live process)
    /// AND the RBS-loader one. An argument the host process cannot resolve
    /// gets no disjoint verdict from `host_ordering` at all — exactly the
    /// uncertainty that sends the reference's pass-0 pick to `contested?`.
    pub fn classes_proven_disjoint(&self, arg_class: &str, param_name: &str) -> bool {
        let param_name = param_name.strip_prefix("::").unwrap_or(param_name);
        if self.is_qualified_module(param_name) || self.is_synthesized_stub(param_name) {
            return false;
        }
        matches!(
            Self::host_ordering(arg_class, param_name),
            Some(ClassOrdering::Disjoint)
        ) && matches!(
            self.class_ordering(arg_class, param_name),
            ClassOrdering::Disjoint
        )
    }

    /// The `class_subtype_result` verdict for one (arg, param) pair answered
    /// entirely from the generated `HOST_CLASSES` mirror (rigor-rs#809).
    /// `None` ⇒ the argument does not host-resolve, the reference's `maybe`,
    /// and the caller falls back to the RBS-chain path — a proven `no` needs
    /// the argument's own `resolve_class`. When the argument resolves, the
    /// reference never returns to RBS: both-resolved answers `actual <=
    /// target` on canonical names (`Module#name`, so aliases collapse), and
    /// actual-only runs `subtype_result_via_ancestors` — the spelled target
    /// name against the actual's canonical ancestor names, `no` when absent.
    fn host_ordering(a: &str, p: &str) -> Option<ClassOrdering> {
        let a_host = host_class(a)?;
        // Upstream #3384 (`Acceptance#class_subtype_result`): a host `no`
        // against an ancestor only RBS declares is withheld as `maybe` —
        // `Tempfile < Delegator` in the analyzer process cannot refute the
        // RBS `class Tempfile < File`.
        if Self::rbs_only_ancestor(a, p) {
            let p_bare = p.strip_prefix("::").unwrap_or(p);
            let refuted = match host_class(p) {
                Some(p_host) => {
                    a_host.canonical != p_host.canonical
                        && !a_host.ancestors.contains(&p_host.canonical)
                }
                None => !a_host.ancestors.contains(&p_bare),
            };
            if refuted {
                return None;
            }
        }
        Some(match host_class(p) {
            Some(p_host) if a_host.canonical == p_host.canonical => ClassOrdering::Equal,
            Some(p_host) if a_host.ancestors.contains(&p_host.canonical) => {
                ClassOrdering::Subclass
            }
            Some(p_host) if p_host.ancestors.contains(&a_host.canonical) => {
                ClassOrdering::Superclass
            }
            Some(_) => ClassOrdering::Disjoint,
            None if a_host.ancestors.contains(&p) => ClassOrdering::Subclass,
            None => ClassOrdering::Disjoint,
        })
    }

    /// `MemberConsistency::RbsProof::RBS_ONLY_ANCESTORS` (upstream #3384,
    /// `member_consistency.rb`): for a class whose RBS chain disagrees with
    /// Ruby's, the named ancestors RBS declares that Ruby's hierarchy lacks.
    /// Transcribed from the pin; upstream's ancestry guard spec derives it.
    const RBS_ONLY_ANCESTORS: &'static [(&'static str, &'static [&'static str])] = &[(
        "Tempfile",
        &["File", "IO", "Enumerable", "File::Constants", "Object", "Kernel", "PP::ObjectMixin"],
    )];

    /// `Acceptance#rbs_only_ancestor?`: both names without a `::` prefix.
    fn rbs_only_ancestor(actual: &str, target: &str) -> bool {
        let actual = actual.strip_prefix("::").unwrap_or(actual);
        let target = target.strip_prefix("::").unwrap_or(target);
        Self::RBS_ONLY_ANCESTORS
            .iter()
            .any(|(class, ancestors)| *class == actual && ancestors.contains(&target))
    }

    /// An interface parameter accepts `arg_class` iff that class implements every
    /// method the interface requires (the reference `interface_accepts_arg?` /
    /// `arg_class_has_method?`). Conservative on the unknown side: an unresolvable
    /// / empty interface admits, and an arg class NOT RBS-known admits (the class
    /// MIGHT implement the conversion via metaprogramming — the reference returns
    /// true when the class definition is nil). Only a KNOWN arg class that
    /// provably lacks a required method rejects.
    fn interface_accepts_arg(&self, name: &str, arg_class: &str) -> bool {
        match self.interface_methods(name) {
            Some(methods) if !methods.is_empty() => {
                // An arg class not RBS-known might implement the conversion via
                // metaprogramming (the reference returns true on a nil definition).
                if !self.knows_class(arg_class) {
                    return true;
                }
                methods.iter().all(|m| self.class_has_method(arg_class, m))
            }
            // Unknown or empty interface admits conservatively.
            _ => true,
        }
    }

    // -- Sig-gen-only precise declared-return accessors (ADR-14 slice 10) ------
    //
    // These are NOT diagnostic predicates. `class_has_method` /
    // `class_has_singleton_method` deliberately "assume present" on an incomplete
    // ancestor chain (a diagnostic must never witness false absence), which
    // conflates *not declared* with *declared, return unresolvable*. sig-gen's
    // generation-time classification needs those apart: NotDeclared ⇒ emit
    // `# [new]`, Declared(unresolvable) ⇒ silently DROP. The three-valued
    // `Option<Option<&str>>` encoding carries that distinction, and these
    // accessors NEVER assume-present — an incomplete chain with the method absent
    // yields `Some(None)` (the conservative DROP), never `None`.

    /// Whether the flattened ancestor chain of `class` is fully loaded (every
    /// referenced ancestor is in the RBS set). **Sig-gen only.**
    pub fn chain_complete(&self, class: &str) -> bool {
        self.ancestors(class).1
    }

    /// **Sig-gen only — NOT a diagnostic predicate.** Precise three-valued
    /// declared INSTANCE-return lookup over the ancestor chain:
    /// - `None` ⇒ the method is not declared anywhere on a COMPLETE chain
    ///   (⇒ sig-gen emits `# [new]`);
    /// - `Some(None)` ⇒ declared (or the chain is incomplete, so a declaration
    ///   may exist upstream) but the return is not a single bare concrete class
    ///   (⇒ sig-gen DROPs, conservatively);
    /// - `Some(Some(c))` ⇒ declared, resolvable return class `c`.
    ///
    /// The return-class resolution is exactly [`Self::method_return`]'s (a single
    /// bare concrete `ClassInstanceType` across all overloads, else `None`).
    pub fn declared_instance_return(&self, class: &str, method: &str) -> Option<Option<&'static str>> {
        if !self.classes.contains_key(class) {
            return None;
        }
        let (chain, complete) = self.ancestors(class);
        match self.lookup_on_chain(&chain, method) {
            Some((ret, _, _)) => Some(self.resolve_call_site_return(ret, class)),
            None if complete => None,
            None => Some(None),
        }
    }

    /// **Sig-gen only — NOT a diagnostic predicate.** The singleton counterpart
    /// of [`Self::declared_instance_return`], over the same surface
    /// [`Self::class_has_singleton_method`] checks: own `def self.x` up the
    /// superclass chain, every `extend`ed module's INSTANCE methods, and the
    /// INSTANCE methods of the five base classes (`Class`/`Module`/`Object`/
    /// `Kernel`/`BasicObject`) the class object is itself an instance of. A
    /// singleton ALIAS resolves as `Some(None)` (declared, return unresolved ⇒
    /// DROP) rather than being missed.
    pub fn declared_singleton_return(&self, class: &str, method: &str) -> Option<Option<&'static str>> {
        if !self.classes.contains_key(class) {
            return None;
        }
        // (a) own singleton methods up the superclass chain + extends' instance.
        let (ret_a, found_a, complete_a) = self.singleton_return_lookup(class, method);
        if found_a {
            return Some(ret_a);
        }
        // (b) the class object's own ancestry (it is a `Class`): the instance
        //     surface of the five base classes.
        let (ret_b, found_b, bases_loaded) =
            self.singleton_bases_return(method, self.receiver_is_module(class));
        if found_b {
            return Some(ret_b);
        }
        // Not found anywhere: a precise NotDeclared only when the whole surface
        // is known; otherwise the conservative DROP.
        if complete_a && bases_loaded {
            None
        } else {
            Some(None)
        }
    }

    /// Walk `class_name`'s singleton superclass chain resolving the return of the
    /// first `def self.x` / extended-module-instance / singleton-alias match.
    /// Returns `(return, found, complete)`; `complete` is `false` when a
    /// referenced superclass or extended module is not loaded. An alias match
    /// yields `(None, true, _)` (declared, unresolved ⇒ DROP).
    fn singleton_return_lookup(
        &self,
        class_name: &str,
        method: &str,
    ) -> (Option<&'static str>, bool, bool) {
        let mut chain: Vec<&'static str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut complete = true;
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let Some((&key, entry)) = self.classes.get_key_value(name) else {
                complete = false;
                break;
            };
            if !seen.insert(key) {
                break;
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return (None, true, false);
            }
            chain.push(key);
            for &module in &entry.extends {
                if !self.classes.contains_key(module) {
                    complete = false;
                }
            }
            cur = entry.superclass;
        }
        // (1) direct `def self.x` on any class in the chain.
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                if let Some(&(ret, _, _)) = entry.singleton_methods.get(method) {
                    return (ret, true, complete);
                }
            }
        }
        // (2) an `extend`ed module's INSTANCE method's return.
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                for &module in &entry.extends {
                    if self.classes.contains_key(module) {
                        let (mod_chain, _) = self.ancestors(module);
                        if let Some((ret, _, _)) = self.lookup_on_chain(&mod_chain, method) {
                            // A call-site `instance` return means "an instance
                            // of the receiver" — through an `extend`, the
                            // receiver is the class OBJECT, which this flat slot
                            // cannot spell. Decline to Dynamic rather than
                            // guess.
                            return (drop_call_site_return(ret), true, complete);
                        }
                        if self.short_extended_module_surface_has(module, method) {
                            // Present via an alias resolved through the
                            // extended module's self-types; the flat return
                            // slot cannot name the target's return (DROP).
                            return (None, true, complete);
                        }
                    }
                }
            }
        }
        // (3) a singleton alias ⇒ declared, but the return is not resolved here
        //     ⇒ DROP (safer than mis-emitting `# [new]`).
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                if entry.singleton_aliases.contains_key(method) {
                    return (None, true, complete);
                }
            }
        }
        (None, false, complete)
    }

    /// The INSTANCE-method return of `method` on the class object's own ancestry
    /// (the five base classes), plus whether all five are loaded — the
    /// return-resolving twin of [`Self::singleton_bases_lookup`].
    fn singleton_bases_return(
        &self,
        method: &str,
        receiver_is_module: bool,
    ) -> (Option<&'static str>, bool, bool) {
        if self.singleton_base_failed(receiver_is_module) {
            return (None, false, false);
        }
        let base = if receiver_is_module { "Module" } else { "Class" };
        if !self.qualified.contains_key(base) {
            return (None, false, false);
        }
        let (chain, complete) = self.qualified_ancestors(base);
        if let Some((ret, _, _)) = self.lookup_on_qualified_chain(&chain, method) {
            // Same as the `extend` path: the receiver here is a class
            // object, so a call-site `instance` return declines.
            return (drop_call_site_return(ret), true, complete);
        }
        (None, false, complete)
    }

    /// The first declarer of `method` on `class_name`'s SINGLETON surface,
    /// and whether its declaration returns `bot` on every overload — the
    /// member half of `branch_terminates?`'s Bot arm for a `<Const>.m` call
    /// (`Process.exit` hands `exit` to `Kernel#exit` through the class
    /// object's own ancestry, rigor-rs#1011).
    ///
    /// The surface order mirrors [`Self::declared_singleton_return`]'s
    /// walk: `def self.x` on the own superclass chain first, then an
    /// `extend`ed module's instance member, then the five base classes'
    /// instance surface ([`Self::singleton_bases_return`]'s `Class` /
    /// `Module` / `Object` / `Kernel` / `BasicObject` — `Kernel#exit`
    /// answers for any class that does not declare `exit` itself). An
    /// alias hit declares the name but cannot carry the flag
    /// (`(alias, false)` — decline, the reference may still resolve the
    /// target). `None` ⇒ nothing on the surface declares `method`, or a
    /// chain is incomplete — the caller declines either way, never a wrong
    /// answer.
    pub fn singleton_member_bot_definer(
        &self,
        class_name: &str,
        method: &str,
    ) -> Option<(&'static str, bool)> {
        if self.singleton_receiver_failed(class_name) {
            return None;
        }
        let mut chain: Vec<&'static str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cur = Some(class_name);
        while let Some(name) = cur {
            let (&key, entry) = self.classes.get_key_value(name)?;
            if !seen.insert(key) {
                break;
            }
            if entry.singleton_unbuildable && (!entry.singleton_def_nil || key == class_name) {
                return None;
            }
            chain.push(key);
            cur = entry.superclass;
        }
        // (1) a direct `def self.x` on any class in the chain.
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                if entry.singleton_methods.contains_key(method) {
                    return Some((anc, entry.bot_singleton_methods.contains(method)));
                }
                if entry.singleton_aliases.contains_key(method) {
                    return Some((anc, false));
                }
            }
        }
        // (2) an `extend`ed module's instance member, on the same chain.
        for &anc in &chain {
            if let Some(entry) = self.classes.get(anc) {
                for &module in &entry.extends {
                    if let Some(me) = self.classes.get(module) {
                        if me.methods.contains_key(method) {
                            return Some((module, me.bot_methods.contains(method)));
                        }
                        if me.aliases.contains_key(method) {
                            return Some((module, false));
                        }
                    }
                }
            }
        }
        // (3) the class object's own ancestry — the base chain a class
        //     object (Class) or module object (Module) is an instance of.
        let base = if self.receiver_is_module(class_name) { "Module" } else { "Class" };
        if !self.qualified.contains_key(base) {
            return None;
        }
        let (chain, complete) = self.qualified_ancestors(base);
        if !complete {
            return None;
        }
        for anc in chain {
            if let Some(entry) = self.qualified.get(anc) {
                if entry.methods.contains_key(method) {
                    return Some((anc, entry.bot_methods.contains(method)));
                }
                if entry.aliases.contains_key(method) {
                    return Some((anc, false));
                }
            }
        }
        None
    }

    /// The entry for `key` in the given method table.
    fn method_table_entry(&self, table: MethodTable, key: &'static str) -> Option<&ClassEntry> {
        match table {
            MethodTable::Short => self.classes.get(key),
            MethodTable::Qualified => self.qualified.get(key),
            MethodTable::Interface => None,
        }
    }

    /// Resolve an interface reference (written name + lexical context) to its
    /// key in [`Self::interface_members`]. Interfaces are not in the class
    /// `qualified` registry, so the flattened interface map is the declaration
    /// set consulted here.
    fn resolve_interface_key(&self, written: &str, ctx: &[&'static str]) -> Option<&'static str> {
        if let Some(abs) = written.strip_prefix("::") {
            return self
                .interface_members
                .get_key_value(abs)
                .map(|(&k, _)| k);
        }
        for scope in ctx.iter().rev() {
            let cand = format!("{scope}::{written}");
            if let Some((&k, _)) = self.interface_members.get_key_value(cand.as_str()) {
                return Some(k);
            }
        }
        self.interface_members
            .get_key_value(written)
            .map(|(&k, _)| k)
    }

    /// The short-key twin of [`Self::resolve_written_ref`]: a written header
    /// reference resolved to a key in the short `classes` map. A nested
    /// qualified target falls back to its leaf, matching the short map's
    /// deliberate leaf merge.
    fn resolve_short_ref(&self, written: &str, ctx: &[&'static str]) -> Option<&'static str> {
        let q = self.resolve_written_ref(written, ctx)?;
        if let Some((&k, _)) = self.classes.get_key_value(q) {
            return Some(k);
        }
        let leaf = q.rsplit("::").next().unwrap_or(q);
        self.classes.get_key_value(leaf).map(|(&k, _)| k)
    }

    /// Direct `include _Interface` targets on `entry`, in declaration order.
    /// `None` marks a written interface include the interface map does not
    /// know (the reference's `build_interface`/`build_instance` fails there).
    fn direct_interface_keys(&self, entry: &ClassEntry) -> Option<Vec<&'static str>> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut saw_written = false;
        for (w, ctx) in &entry.includes_written {
            saw_written = true;
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if leaf.starts_with('_') {
                let key = self.resolve_interface_key(w, ctx)?;
                if !out.contains(&key) {
                    out.push(key);
                }
            } else if let Some(key) = self.resolve_interface_key(w, ctx) {
                if self.interface_members.contains_key(key) && !out.contains(&key) {
                    out.push(key);
                }
            }
        }
        if !saw_written {
            for inc in &entry.includes {
                let leaf = inc.rsplit("::").next().unwrap_or(inc);
                if leaf.starts_with('_') || self.interface_members.contains_key(*inc) {
                    let key = self
                        .interface_members
                        .get_key_value(leaf)
                        .or_else(|| self.interface_members.get_key_value(*inc))
                        .map(|(&k, _)| k)?;
                    if !out.contains(&key) {
                        out.push(key);
                    }
                }
            }
        }
        Some(out)
    }

    /// The RBS MRO chain for `key` in `table`'s registry, used for ALIAS
    /// ORIGINAL resolution (`define_instance` order): prepended modules
    /// (last-declared first), the entry itself, included modules
    /// (last-declared first), then a class's superclass chain. A module has no
    /// superclass (`Object` is its implicit self-type only when it declares
    /// none, consulted separately). Interfaces are skipped here — they are
    /// consulted ahead of included modules by the caller.
    fn collect_alias_mro(
        &self,
        table: MethodTable,
        key: &'static str,
        out: &mut Vec<&'static str>,
        seen: &mut HashSet<&'static str>,
    ) {
        let Some(entry) = self.method_table_entry(table, key) else {
            return;
        };
        if !seen.insert(key) {
            return;
        }
        match table {
            MethodTable::Qualified => {
                for (w, ctx) in entry.prepends_written.iter().rev() {
                    if let Some(target) = self.resolve_written_ref(w, ctx) {
                        if self.qualified.get(target).is_some_and(|e| e.is_module) {
                            self.collect_alias_mro(table, target, out, seen);
                        }
                    }
                }
                out.push(key);
                for (w, ctx) in entry.includes_written.iter().rev() {
                    if let Some(target) = self.resolve_written_ref(w, ctx) {
                        if self.qualified.get(target).is_some_and(|e| e.is_module) {
                            self.collect_alias_mro(table, target, out, seen);
                        }
                    }
                }
                if !entry.is_module {
                    let sup = match &entry.superclass_written {
                        Some((w, ctx)) => self.resolve_written_ref(w, ctx),
                        None => self.qualified_default_superclass(key, entry),
                    };
                    if let Some(sup) = sup {
                        if self.qualified.get(sup).is_some_and(|e| !e.is_module) {
                            self.collect_alias_mro(table, sup, out, seen);
                        }
                    }
                }
            }
            MethodTable::Short => {
                for pre in entry.prepends.iter().rev() {
                    if self.classes.get(pre).is_some_and(|e| e.is_module) {
                        self.collect_alias_mro(table, pre, out, seen);
                    }
                }
                out.push(key);
                for inc in entry.includes.iter().rev() {
                    if self.classes.get(inc).is_some_and(|e| e.is_module) {
                        self.collect_alias_mro(table, inc, out, seen);
                    }
                }
                if !entry.is_module {
                    if let Some(sup) = entry.superclass {
                        if self.classes.get(sup).is_some_and(|e| !e.is_module) {
                            self.collect_alias_mro(table, sup, out, seen);
                        }
                    }
                }
            }
            MethodTable::Interface => {}
        }
    }

    fn alias_mro_chain(&self, table: MethodTable, key: &'static str) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        self.collect_alias_mro(table, key, &mut out, &mut seen);
        out
    }

    /// Resolve a direct (non-alias) method target's flat slot.
    fn resolved_slot(&self, target: ResolvedMethod) -> Option<StoredMethodDef> {
        match target.table {
            MethodTable::Short => self
                .classes
                .get(target.owner)?
                .methods
                .get(target.method)
                .copied(),
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)?
                .methods
                .get(target.method)
                .copied(),
            MethodTable::Interface => self
                .interface_members
                .get(target.owner)?
                .methods
                .get(target.method)
                .copied(),
        }
    }

    /// Resolve a direct method target's per-overload shapes.
    fn resolved_overloads(&self, target: ResolvedMethod) -> Option<&[OverloadSignature]> {
        match target.table {
            MethodTable::Short => self
                .classes
                .get(target.owner)?
                .method_overloads
                .get(target.method)
                .map(Vec::as_slice),
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)?
                .method_overloads
                .get(target.method)
                .map(Vec::as_slice),
            MethodTable::Interface => self
                .interface_members
                .get(target.owner)?
                .method_overloads
                .get(target.method)
                .map(Vec::as_slice),
        }
    }

    /// Resolve a direct method target's tuple return shapes.
    fn resolved_tuple(&self, target: ResolvedMethod) -> Option<&[RbsReturnShape]> {
        match target.table {
            MethodTable::Short => self
                .classes
                .get(target.owner)?
                .tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)?
                .tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
            MethodTable::Interface => self
                .interface_members
                .get(target.owner)?
                .tuple_returns
                .get(target.method)
                .map(Vec::as_slice),
        }
    }

    /// Resolve a direct method target's block-overload return.
    fn resolved_block_return(&self, target: ResolvedMethod) -> Option<&'static str> {
        match target.table {
            MethodTable::Short => self
                .classes
                .get(target.owner)?
                .block_returns
                .get(target.method)
                .copied(),
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)?
                .block_returns
                .get(target.method)
                .copied(),
            MethodTable::Interface => self
                .interface_members
                .get(target.owner)?
                .block_returns
                .get(target.method)
                .copied(),
        }
    }

    /// Resolve a direct method target's block-free overload return.
    fn resolved_block_free_return(&self, target: ResolvedMethod) -> Option<&'static str> {
        match target.table {
            MethodTable::Short => self
                .classes
                .get(target.owner)?
                .block_free_returns
                .get(target.method)
                .copied(),
            MethodTable::Qualified => self
                .qualified
                .get(target.owner)?
                .block_free_returns
                .get(target.method)
                .copied(),
            MethodTable::Interface => self
                .interface_members
                .get(target.owner)?
                .block_free_returns
                .get(target.method)
                .copied(),
        }
    }

    /// Whether a direct method target is declared `-> void`.
    fn resolved_is_void(&self, target: ResolvedMethod) -> bool {
        match target.table {
            MethodTable::Short => self.classes.get(target.owner).is_some_and(|e| {
                e.void_methods.contains(target.method)
            }),
            MethodTable::Qualified => self.qualified.get(target.owner).is_some_and(|e| {
                e.void_methods.contains(target.method)
            }),
            MethodTable::Interface => self.interface_members.get(target.owner).is_some_and(|e| {
                e.void_methods.contains(target.method)
            }),
        }
    }

    /// Resolve an instance `alias`'s original in RBS's `define_instance`
    /// order (rigor-rs#1302): the declaring entry's own members and directly
    /// included interfaces, then the part of the RECEIVER's definition built
    /// before this entry (its MRO chain after the declaring entry, plus a
    /// module receiver's self-types), and finally the declaring module's
    /// self-types.
    #[allow(clippy::too_many_arguments)]
    fn resolve_alias_in_entry(
        &self,
        table: MethodTable,
        key: &'static str,
        entry: &ClassEntry,
        method: &str,
        old: &'static str,
        receiver_key: Option<&'static str>,
        receiver_chain: &[&'static str],
        visits: &mut ResolveVisits,
    ) -> Option<ResolvedMethod> {
        if entry.instance_unbuildable
            && !((entry.instance_def_nil && !entry.instance_alias_only)
                || (entry.instance_alias_only && receiver_key != Some(key)))
        {
            return None;
        }
        let alias_name = entry.aliases.get_key_value(method).map(|(&k, _)| k)?;
        if old == alias_name {
            // Self-alias (`alias p p`): the own key is not an original; RBS
            // resolves it against the inherited/self-type surface.
            return self
                .resolve_non_own_in_entry(
                    table,
                    key,
                    entry,
                    old,
                    receiver_key,
                    receiver_chain,
                    visits,
                )
                .map(ResolvedMethod::as_alias);
        }
        let guard = (table, key, alias_name);
        if visits.aliases.contains(&guard) {
            return None;
        }
        visits.aliases.push(guard);
        let out = self
            .resolve_entry_method_in_context(
                table,
                key,
                entry,
                old,
                receiver_key,
                receiver_chain,
                visits,
            )
            .map(ResolvedMethod::as_alias);
        visits.aliases.pop();
        out
    }

    /// Resolve `method` in `entry`'s own `define_instance` context: own direct
    /// members/aliases first, then [`Self::resolve_non_own_in_entry`].
    #[allow(clippy::too_many_arguments)]
    fn resolve_entry_method_in_context(
        &self,
        table: MethodTable,
        key: &'static str,
        entry: &ClassEntry,
        method: &str,
        receiver_key: Option<&'static str>,
        receiver_chain: &[&'static str],
        visits: &mut ResolveVisits,
    ) -> Option<ResolvedMethod> {
        if entry.instance_unbuildable
            && !((entry.instance_def_nil && !entry.instance_alias_only)
                || (entry.instance_alias_only && receiver_key != Some(key)))
        {
            return None;
        }
        if let Some((&name, _)) = entry.methods.get_key_value(method) {
            return Some(ResolvedMethod {
                table,
                owner: key,
                method: name,
                via_alias: false,
            });
        }
        if let Some((&alias_name, &old)) = entry.aliases.get_key_value(method) {
            if old == alias_name {
                return self
                    .resolve_non_own_in_entry(
                        table,
                        key,
                        entry,
                        method,
                        receiver_key,
                        receiver_chain,
                        visits,
                    )
                    .map(ResolvedMethod::as_alias);
            }
            let guard = (table, key, alias_name);
            if visits.aliases.contains(&guard) {
                return None;
            }
            visits.aliases.push(guard);
            let out = self
                .resolve_entry_method_in_context(
                    table,
                    key,
                    entry,
                    old,
                    receiver_key,
                    receiver_chain,
                    visits,
                )
                .map(ResolvedMethod::as_alias);
            visits.aliases.pop();
            return out;
        }
        self.resolve_non_own_in_entry(
            table,
            key,
            entry,
            method,
            receiver_key,
            receiver_chain,
            visits,
        )
    }

    /// The non-own half of `entry`'s alias context: direct included
    /// interfaces, then the receiver's MRO chain after `entry` (the receiver
    /// definition built before this entry), then a module receiver's
    /// self-types, then the declaring module's own self-types.
    #[allow(clippy::too_many_arguments)]
    fn resolve_non_own_in_entry(
        &self,
        table: MethodTable,
        key: &'static str,
        entry: &ClassEntry,
        method: &str,
        receiver_key: Option<&'static str>,
        receiver_chain: &[&'static str],
        visits: &mut ResolveVisits,
    ) -> Option<ResolvedMethod> {
        let interfaces = self.direct_interface_keys(entry)?;
        for iface in interfaces {
            let members = self.interface_members.get(iface)?;
            if let Some((&name, _)) = members.methods.get_key_value(method) {
                return Some(ResolvedMethod {
                    table: MethodTable::Interface,
                    owner: iface,
                    method: name,
                    via_alias: false,
                });
            }
        }
        if let Some(pos) = receiver_chain.iter().position(|&k| k == key) {
            for &anc in &receiver_chain[pos + 1..] {
                let Some(e) = self.method_table_entry(table, anc) else {
                    continue;
                };
                if e.instance_unbuildable
                    && !((e.instance_def_nil && !e.instance_alias_only)
                        || (e.instance_alias_only && receiver_key != Some(anc)))
                {
                    return None;
                }
                if let Some((&name, _)) = e.methods.get_key_value(method) {
                    return Some(ResolvedMethod {
                        table,
                        owner: anc,
                        method: name,
                        via_alias: false,
                    });
                }
                if let Some((_, &old)) = e.aliases.get_key_value(method) {
                    return self.resolve_alias_in_entry(
                        table,
                        anc,
                        e,
                        method,
                        old,
                        receiver_key,
                        receiver_chain,
                        visits,
                    );
                }
                if !e.includes_written.is_empty() || !e.includes.is_empty() {
                    let interfaces = self.direct_interface_keys(e)?;
                    for iface in interfaces {
                        let members = self.interface_members.get(iface)?;
                        if let Some((&name, _)) = members.methods.get_key_value(method) {
                            return Some(ResolvedMethod {
                                table: MethodTable::Interface,
                                owner: iface,
                                method: name,
                                via_alias: false,
                            });
                        }
                    }
                }
            }
        }
        if let Some(rkey) = receiver_key {
            if let Some(rentry) = self.method_table_entry(table, rkey) {
                if rentry.is_module {
                    if let Some(found) =
                        self.resolve_module_self_type_method(table, rkey, rentry, method, visits)
                    {
                        return Some(found);
                    }
                }
            }
        }
        if entry.is_module && receiver_key != Some(key) {
            return self.resolve_module_self_type_method(table, key, entry, method, visits);
        }
        None
    }

    /// A module's self-types contribute their full instance definitions to
    /// its own definition; RBS's `self_type_methods` hash keeps the later
    /// declared self-type for a duplicate name. Interfaces resolve through
    /// their flattened signature tables.
    fn resolve_module_self_type_method(
        &self,
        table: MethodTable,
        _key: &'static str,
        entry: &ClassEntry,
        method: &str,
        visits: &mut ResolveVisits,
    ) -> Option<ResolvedMethod> {
        if entry.self_types_written.is_empty() {
            let object = match table {
                MethodTable::Short => self.classes.get_key_value("Object").map(|(&k, _)| k),
                MethodTable::Qualified => {
                    self.qualified.get_key_value("Object").map(|(&k, _)| k)
                }
                MethodTable::Interface => None,
            }?;
            return self.resolve_full_instance_method(table, object, method, visits);
        }
        for (w, ctx) in entry.self_types_written.iter().rev() {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            let iface = self.resolve_interface_key(w, ctx);
            if leaf.starts_with('_') || iface.is_some() {
                let iface = iface?;
                let members = self.interface_members.get(iface)?;
                if let Some((&name, _)) = members.methods.get_key_value(method) {
                    return Some(ResolvedMethod {
                        table: MethodTable::Interface,
                        owner: iface,
                        method: name,
                        via_alias: false,
                    });
                }
                continue;
            }
            let target = match table {
                MethodTable::Short => self.resolve_short_ref(w, ctx),
                MethodTable::Qualified => self.resolve_written_ref(w, ctx),
                MethodTable::Interface => None,
            };
            let target = target?;
            let target_entry = self.method_table_entry(table, target)?;
            if (target_entry.instance_unbuildable && !target_entry.instance_def_nil)
                || visits.full.contains(&(table, target))
            {
                return None;
            }
            if let Some(found) =
                self.resolve_full_instance_method(table, target, method, visits)
            {
                return Some(found);
            }
        }
        None
    }

    /// Resolve `method` on `key`'s FULL instance definition (receiver lookup):
    /// walk the existing ancestor chain (prepends, self, includes,
    /// superclass), resolving each alias in its declaring entry's context, and
    /// finally (for a module receiver) its self-types' full definitions.
    fn resolve_full_instance_method(
        &self,
        table: MethodTable,
        key: &'static str,
        method: &str,
        visits: &mut ResolveVisits,
    ) -> Option<ResolvedMethod> {
        let entry = self.method_table_entry(table, key)?;
        if entry.instance_unbuildable {
            return None;
        }
        let cycle_failed = self
            .definition_build_facts
            .failures
            .get(key)
            .is_some_and(|f| f.error_class == "RBS::RecursiveAncestorError");
        if cycle_failed && !self.instance_definition_buildable(key) {
            return None;
        }
        if visits.full.contains(&(table, key)) {
            return None;
        }
        visits.full.push((table, key));
        // RBS's receiver MRO: prepended modules (last first), the receiver,
        // included modules (last first), then a class's superclass chain.
        // `define_instance` builds the receiver definition in this priority
        // order, so alias originals see exactly the entries after their
        // declaring entry (rigor-rs#1302).
        let chain = self.alias_mro_chain(table, key);
        let out = (|| {
            for &anc in &chain {
                let Some(e) = self.method_table_entry(table, anc) else {
                    continue;
                };
                if e.instance_unbuildable && !e.instance_def_nil && anc != key {
                    return None;
                }
                if let Some((&name, _)) = e.methods.get_key_value(method) {
                    return Some(ResolvedMethod {
                        table,
                        owner: anc,
                        method: name,
                        via_alias: false,
                    });
                }
                if let Some((_, &old)) = e.aliases.get_key_value(method) {
                    return self.resolve_alias_in_entry(
                        table,
                        anc,
                        e,
                        method,
                        old,
                        Some(key),
                        &chain,
                        visits,
                    );
                }
                if !e.includes_written.is_empty() || !e.includes.is_empty() {
                    let interfaces = self.direct_interface_keys(e)?;
                    for iface in interfaces {
                        let members = self.interface_members.get(iface)?;
                        if let Some((&name, _)) = members.methods.get_key_value(method) {
                            return Some(ResolvedMethod {
                                table: MethodTable::Interface,
                                owner: iface,
                                method: name,
                                via_alias: false,
                            });
                        }
                    }
                }
            }
            if entry.is_module {
                return self.resolve_module_self_type_method(table, key, entry, method, visits);
            }
            None
        })();
        visits.full.pop();
        out
    }

    fn resolve_method_on_key(
        &self,
        table: MethodTable,
        key: &'static str,
        method: &str,
    ) -> Option<ResolvedMethod> {
        let mut visits = ResolveVisits::default();
        self.resolve_full_instance_method(table, key, method, &mut visits)
    }

    fn resolve_method_on_chain(
        &self,
        table: MethodTable,
        chain: &[&'static str],
        method: &str,
    ) -> Option<ResolvedMethod> {
        let mut visits = ResolveVisits::default();
        for &anc in chain {
            let Some(e) = self.method_table_entry(table, anc) else {
                continue;
            };
            if e.instance_unbuildable && !e.instance_def_nil {
                continue;
            }
            if let Some((&name, _)) = e.methods.get_key_value(method) {
                return Some(ResolvedMethod {
                    table,
                    owner: anc,
                    method: name,
                    via_alias: false,
                });
            }
            if let Some((_, &old)) = e.aliases.get_key_value(method) {
                return self.resolve_alias_in_entry(
                    table,
                    anc,
                    e,
                    method,
                    old,
                    None,
                    chain,
                    &mut visits,
                );
            }
        }
        None
    }

    /// Find `method`'s `(return, arity)` on the flattened ancestor chain,
    /// resolving instance `alias`es in each declaring entry's own context.
    /// The first ancestor that defines `method` directly wins; otherwise an
    /// ancestor's alias resolves through its own members, interfaces, included
    /// modules, superclass or self-types (rigor-rs#1302).
    fn lookup_on_chain(
        &self,
        chain: &[&'static str],
        method: &str,
    ) -> Option<(Option<&'static str>, ArityEnvelope, bool)> {
        let target = self.resolve_method_on_chain(MethodTable::Short, chain, method)?;
        self.resolved_slot(target)
    }

    /// Compute the flattened ancestor chain for `class_name`: the class itself,
    /// then its included modules, then its superclass's chain, recursively.
    /// Returns `(chain, complete)` where `complete` is `false` if any ancestor
    /// name referenced along the way is NOT in the loaded set (so absence must
    /// not be witnessed).
    fn ancestors(&self, class_name: &str) -> (Vec<&'static str>, bool) {
        // rigor-rs#658 — the chain is a pure function of `classes`; memoize
        // it once per queried class (`Array`'s chain was re-collected per
        // `type_call` level of a mutator chain). A class name the tables
        // do not hold cannot key the memo — `collect` declines it at once.
        let Some((&key, _)) = self.classes.get_key_value(class_name) else {
            let mut order: Vec<&'static str> = Vec::new();
            let mut seen: HashSet<&str> = HashSet::new();
            let mut complete = true;
            self.collect(class_name, &mut order, &mut seen, &mut complete, true);
            return (order, complete);
        };
        if let Some(hit) = self.ancestors_memo.lock().unwrap().get(&key) {
            return (**hit).clone();
        }
        let mut order: Vec<&'static str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut complete = true;
        self.collect(class_name, &mut order, &mut seen, &mut complete, true);
        let out = (order, complete);
        self.ancestors_memo
            .lock()
            .unwrap()
            .insert(key, AncestorChain::new(out.clone()));
        out
    }

    fn collect(
        &self,
        name: &str,
        order: &mut Vec<&'static str>,
        seen: &mut HashSet<&'static str>,
        complete: &mut bool,
        at_start: bool,
    ) {
        let Some((&key, entry)) = self.classes.get_key_value(name) else {
            // Referenced ancestor not loaded ⇒ chain incomplete.
            *complete = false;
            return;
        };
        if !seen.insert(key) {
            return;
        }
        // A class whose INSTANCE definition the reference cannot build has NO
        // known instance surface (its tables were emptied), so a chain passing
        // through it is incomplete — otherwise the empty entry would read as
        // "definitively has nothing" and witness absence both on the class itself
        // and on anything inheriting from or including it. This walk is the
        // instance-side chain, so only the instance flag applies. A
        // `def_nil` entry (the param-mismatch family) is an exception: its
        // nil def contributes empty surface while the descendant's build
        // stands — `i.wut` still fires through a nil `Kernel` (rigor-rs#493).
        // At the walk's own START it stays inconclusive (`Hash` itself must
        // not stand behind `h.zzz`).
        if entry.instance_unbuildable && (!entry.instance_def_nil || at_start) {
            *complete = false;
        }
        // A project module whose self-type clause fails to build, or whose
        // class-like self-type target has an unbuildable instance chain,
        // collapses its own definition and every includer's on the reference
        // (`NoSelfTypeFoundError` / `RecursiveAncestorError`). The short walk
        // covers the core-id dispatch path (`String.new.foo`); the qualified
        // path does the same in `collect_qualified`.
        if entry.is_module && self.qualified_project_sig_classes.contains(key) {
            if entry
                .self_types_written
                .iter()
                .any(|(w, ctx)| !self.self_type_buildable(w, ctx))
            {
                *complete = false;
            } else {
                for (w, ctx) in &entry.self_types_written {
                    let leaf = w.rsplit("::").next().unwrap_or(w);
                    if leaf.starts_with('_') {
                        continue;
                    }
                    if let Some(target) = self.resolve_written_ref(w, ctx) {
                        if !self.qualified_ancestors(target).1 {
                            *complete = false;
                        }
                    } else {
                        *complete = false;
                    }
                }
            }
        }
        // PREPENDED modules sit AHEAD of the class in Ruby's MRO, so they are
        // pushed before it — a `prepend`ed definition wins first-definer-wins
        // over the class's own. (`seen` already holds `key`, so a module that
        // prepends its own prepender terminates.)
        for pre in &entry.prepends {
            self.collect(pre, order, seen, complete, false);
        }
        order.push(key);
        // Included modules sit between the class and its superclass in Ruby's
        // method resolution order; for *existence* the order doesn't matter.
        for inc in &entry.includes {
            // A valid interface include is not a class/module ancestor link;
            // skip it without truncating the chain (rigor-rs#1302).
            let leaf = inc.rsplit("::").next().unwrap_or(inc);
            if (leaf.starts_with('_') || self.interface_members.contains_key(*inc))
                && (self.interface_members.contains_key(*inc)
                    || self.interface_members.contains_key(leaf))
            {
                continue;
            }
            self.collect(inc, order, seen, complete, false);
        }
        if let Some(sup) = entry.superclass {
            self.collect(sup, order, seen, complete, false);
        }
    }

    /// Hardcoded fallback used when the core RBS directory is unavailable. The
    /// chains here mirror the real ancestry (Object/BasicObject/Kernel/…) so the
    /// conservative gate behaves the same, just over fewer methods.
    fn stub() -> Self {
        let mut classes: HashMap<&'static str, ClassEntry> = HashMap::new();

        let mut put = |name: &'static str,
                       superclass: Option<&'static str>,
                       includes: Vec<&'static str>,
                       methods: &[(&'static str, Option<&'static str>, Arity)]| {
            let mut m: HashMap<&'static str, (Option<&'static str>, ArityEnvelope, bool)> =
                HashMap::new();
            for (n, ret, ar) in methods {
                // The stub never models nilable returns (no `?` shapes here) ⇒
                // `false` keeps the fallback conservative: nothing mints
                // `T | nil`, so `possible-nil-receiver` stays silent under it.
                // Every stub entry is arity-ELIGIBLE (the stub declares no
                // keyword parameters at all), so the envelope is always `Some`.
                m.insert(n, (*ret, Some(*ar), false));
            }
            classes.insert(
                name,
                ClassEntry {
                    methods: m,
                    // The stub declares no `-> void` returns.
                    void_methods: HashSet::new(),
                    void_singleton_methods: HashSet::new(),
                    // Nor `-> bot` returns.
                    bot_methods: HashSet::new(),
                    bot_singleton_methods: HashSet::new(),
                    nilable_singleton_methods: HashSet::new(),
                    // The stub declares everything public.
                    private_methods: HashSet::new(),
                    // The stub declares no attribute members.
                    decl_type_params: Vec::new(),
                    type_param_required: None,
                    type_param_names: Vec::new(),
                    plain_ivar_counts: HashMap::new(),
                    plain_civar_counts: HashMap::new(),
                    instance_member_refs: Vec::new(),
                    instance_def_nil: false,
                    singleton_def_nil: false,
                    instance_alias_only: false,
                    singleton_alias_only: false,
                    overload_soft_instance: false,
                    attr_methods: HashSet::new(),
                    singleton_attr_methods: HashSet::new(),
                    ivar_types: HashMap::new(),
                    // The stub models no per-overload param shapes (the ATM
                    // substrate needs the real embedded RBS); empty keeps the
                    // `method_overloads` accessor inert under the fallback.
                    method_overloads: HashMap::new(),
                    // The stub declares no tuple returns either, so the
                    // structured return descriptor is inert under the fallback.
                    tuple_returns: HashMap::new(),
                    singleton_tuple_returns: HashMap::new(),
                    // The stub doesn't model block-form returns (no block-call
                    // result typing under the fallback); empty keeps it
                    // conservative ⇒ a block-bearing call stays Dynamic/silent.
                    block_returns: HashMap::new(),
                    // Likewise no divergent block/block-free overload pairs, so
                    // the block-free return slots stay empty (⇒ the flat return
                    // is the only answer under the fallback).
                    block_free_returns: HashMap::new(),
                    singleton_block_free_returns: HashMap::new(),
                    // The stub lists `size` directly alongside `length`, so it
                    // needs no alias table; real RBS uses `alias size length`.
                    aliases: HashMap::new(),
                    // The stub doesn't model singleton methods (no class-method
                    // typo detection under the fallback); the surface gate stays
                    // conservative because the five base classes' singleton
                    // surface is incomplete here ⇒ always silent.
                    singleton_methods: HashMap::new(),
                    singleton_method_overloads: HashMap::new(),
                    overloading_method_overloads: Vec::new(),
                    overloading_singleton_overloads: Vec::new(),
                    overloading_declared_methods: HashSet::new(),
                    overloading_declared_singletons: HashSet::new(),
                    original_declared_methods: HashSet::new(),
                    original_declared_singletons: HashSet::new(),
                    singleton_aliases: HashMap::new(),
                    superclass,
                    // The stub carries no written references or member contexts
                    // (the qualified return-lookup path needs the real embedded
                    // RBS); empty keeps that path inert under the fallback.
                    superclass_written: None,
                    // The stub records no member-level type references (the
                    // missing-type stub pass needs the real embedded RBS).
                    referenced_type_names: Vec::new(),
                    includes_written: Vec::new(),
                    // The stub models no `prepend` directives.
                    prepends: Vec::new(),
                    prepends_written: Vec::new(),
                    // The stub declares no module self types.
                    self_types_written: Vec::new(),
                    member_ctxs: Vec::new(),
                    // The stub does not distinguish modules from classes; the
                    // raise-non-exception module gate needs the real embedded RBS
                    // (Exception is absent under the stub, so the rule is silent
                    // regardless). `false` keeps it inert.
                    is_module: false,
                    includes,
                    // The stub models no `extend` directives (no class-method
                    // surface under the fallback); empty keeps it conservative.
                    extends: Vec::new(),
                    extends_written: Vec::new(),
                    extends_args: Vec::new(),
                    // The stub carries none of the `UNBUILDABLE_DEFINITIONS`
                    // classes, so the flags are inert under the fallback.
                    instance_unbuildable: false,
                    singleton_unbuildable: false,
                    // The stub declares no overloading reopens.
                    overloading_methods: Vec::new(),
                    overloading_singletons: Vec::new(),
                    overload_pending: HashMap::new(),
                    overload_only_instance: HashSet::new(),
                    instance_source_outside_core: HashMap::new(),
                },
            );
        };

        put("BasicObject", None, vec![], &[("==", Some("TrueClass"), (1, Some(1)))]);
        put(
            "Kernel",
            None,
            vec![],
            &[
                ("class", None, (0, Some(0))),
                ("frozen?", Some("TrueClass"), (0, Some(0))),
                ("tap", None, (0, Some(0))),
                ("inspect", Some("String"), (0, Some(0))),
                ("is_a?", Some("TrueClass"), (1, Some(1))),
                ("nil?", Some("FalseClass"), (0, Some(0))),
                ("to_s", Some("String"), (0, Some(0))),
            ],
        );
        put("Object", Some("BasicObject"), vec!["Kernel"], &[]);
        put(
            "Comparable",
            None,
            vec![],
            &[
                ("<", Some("TrueClass"), (1, Some(1))),
                (">", Some("TrueClass"), (1, Some(1))),
                ("<=", Some("TrueClass"), (1, Some(1))),
                (">=", Some("TrueClass"), (1, Some(1))),
            ],
        );
        put(
            "Numeric",
            Some("Object"),
            vec!["Comparable"],
            &[
                ("+", None, (1, Some(1))),
                ("-", None, (1, Some(1))),
                ("*", None, (1, Some(1))),
                ("abs", None, (0, Some(0))),
                ("zero?", Some("TrueClass"), (0, Some(0))),
            ],
        );
        put(
            "Integer",
            Some("Numeric"),
            vec![],
            &[
                ("+", Some("Integer"), (1, Some(1))),
                ("-", Some("Integer"), (1, Some(1))),
                ("*", Some("Integer"), (1, Some(1))),
                ("abs", Some("Integer"), (0, Some(0))),
                ("succ", Some("Integer"), (0, Some(0))),
                ("pred", Some("Integer"), (0, Some(0))),
                ("to_s", Some("String"), (0, Some(1))),
                ("even?", Some("TrueClass"), (0, Some(0))),
                ("odd?", Some("TrueClass"), (0, Some(0))),
                ("times", None, (0, Some(0))),
            ],
        );
        put(
            "Float",
            Some("Numeric"),
            vec![],
            &[
                ("+", Some("Float"), (1, Some(1))),
                ("-", Some("Float"), (1, Some(1))),
                ("*", Some("Float"), (1, Some(1))),
                ("abs", Some("Float"), (0, Some(0))),
                ("round", Some("Integer"), (0, Some(1))),
                ("ceil", Some("Integer"), (0, Some(1))),
                ("floor", Some("Integer"), (0, Some(1))),
                ("to_i", Some("Integer"), (0, Some(0))),
                ("to_s", Some("String"), (0, Some(0))),
                ("nan?", Some("TrueClass"), (0, Some(0))),
            ],
        );
        put(
            "String",
            Some("Object"),
            vec!["Comparable"],
            &[
                ("length", Some("Integer"), (0, Some(0))),
                ("size", Some("Integer"), (0, Some(0))),
                ("upcase", Some("String"), (0, Some(0))),
                ("downcase", Some("String"), (0, Some(0))),
                ("capitalize", Some("String"), (0, Some(0))),
                ("reverse", Some("String"), (0, Some(0))),
                ("strip", Some("String"), (0, Some(0))),
                ("chomp", Some("String"), (0, Some(1))),
                ("to_s", Some("String"), (0, Some(0))),
                ("to_str", Some("String"), (0, Some(0))),
                ("to_sym", Some("Symbol"), (0, Some(0))),
                ("to_i", Some("Integer"), (0, Some(1))),
                ("to_f", Some("Float"), (0, Some(0))),
                ("index", Some("Integer"), (1, Some(2))),
                ("gsub", Some("String"), (1, Some(2))),
                ("sub", Some("String"), (1, Some(2))),
                ("split", Some("Array"), (0, Some(2))),
                ("include?", Some("TrueClass"), (1, Some(1))),
                ("start_with?", Some("TrueClass"), (0, None)),
                ("end_with?", Some("TrueClass"), (0, None)),
                ("empty?", Some("TrueClass"), (0, Some(0))),
                ("rjust", Some("String"), (1, Some(2))),
                ("ljust", Some("String"), (1, Some(2))),
                ("center", Some("String"), (1, Some(2))),
                ("+", Some("String"), (1, Some(1))),
                ("*", Some("String"), (1, Some(1))),
            ],
        );
        put(
            "Symbol",
            Some("Object"),
            vec!["Comparable"],
            &[
                ("to_s", Some("String"), (0, Some(0))),
                ("to_sym", Some("Symbol"), (0, Some(0))),
                ("to_proc", None, (0, Some(0))),
                ("length", Some("Integer"), (0, Some(0))),
                ("size", Some("Integer"), (0, Some(0))),
                ("upcase", Some("Symbol"), (0, Some(0))),
                ("downcase", Some("Symbol"), (0, Some(0))),
            ],
        );
        put(
            "Enumerable",
            None,
            vec![],
            &[
                ("map", Some("Array"), (0, Some(0))),
                ("each", None, (0, Some(0))),
                ("select", Some("Array"), (0, Some(0))),
                ("reject", Some("Array"), (0, Some(0))),
                ("include?", Some("TrueClass"), (1, Some(1))),
                ("to_a", Some("Array"), (0, Some(0))),
                ("first", None, (0, Some(1))),
            ],
        );
        put(
            "Array",
            Some("Object"),
            vec!["Enumerable"],
            &[
                ("length", Some("Integer"), (0, Some(0))),
                ("size", Some("Integer"), (0, Some(0))),
                ("push", None, (0, None)),
                ("pop", None, (0, Some(1))),
                ("shift", None, (0, Some(1))),
                ("unshift", None, (0, None)),
                ("reverse", Some("Array"), (0, Some(0))),
                ("sort", Some("Array"), (0, Some(0))),
                ("join", Some("String"), (0, Some(1))),
                ("empty?", Some("TrueClass"), (0, Some(0))),
                ("+", Some("Array"), (1, Some(1))),
                ("<<", Some("Array"), (1, Some(1))),
            ],
        );
        put(
            "Hash",
            Some("Object"),
            vec!["Enumerable"],
            &[
                ("length", Some("Integer"), (0, Some(0))),
                ("size", Some("Integer"), (0, Some(0))),
                ("keys", Some("Array"), (0, Some(0))),
                ("values", Some("Array"), (0, Some(0))),
                ("fetch", None, (1, Some(2))),
                ("store", None, (2, Some(2))),
                ("merge", Some("Hash"), (0, None)),
                ("empty?", Some("TrueClass"), (0, Some(0))),
                ("key?", Some("TrueClass"), (1, Some(1))),
                ("to_h", Some("Hash"), (0, Some(0))),
            ],
        );
        put(
            "NilClass",
            Some("Object"),
            vec![],
            &[
                ("to_s", Some("String"), (0, Some(0))),
                ("to_a", Some("Array"), (0, Some(0))),
                ("to_h", Some("Hash"), (0, Some(0))),
                ("to_i", Some("Integer"), (0, Some(0))),
                ("nil?", Some("TrueClass"), (0, Some(0))),
                ("inspect", Some("String"), (0, Some(0))),
            ],
        );
        put(
            "TrueClass",
            Some("Object"),
            vec![],
            &[
                ("to_s", Some("String"), (0, Some(0))),
                ("&", Some("TrueClass"), (1, Some(1))),
                ("|", Some("TrueClass"), (1, Some(1))),
                ("^", Some("TrueClass"), (1, Some(1))),
            ],
        );
        put(
            "FalseClass",
            Some("Object"),
            vec![],
            &[
                ("to_s", Some("String"), (0, Some(0))),
                ("&", Some("FalseClass"), (1, Some(1))),
                ("|", Some("TrueClass"), (1, Some(1))),
                ("^", Some("TrueClass"), (1, Some(1))),
            ],
        );

        // Every curated stub name is a genuine top-level core class, so the
        // whole key set is the top-level set (defect 2: `knows_toplevel_class`
        // of a curated class is `true`, of an unknown name is `false`).
        let toplevel_classes: HashSet<&'static str> = classes.keys().copied().collect();
        let core_stdlib_classes: Arc<HashSet<&'static str>> = Arc::new(classes.keys().copied().collect());
        Self {
            source: RbsSource::Stub,
            max_class_key_len: classes.keys().map(|k| k.len()).max().unwrap_or(0),
            max_toplevel_key_len: toplevel_classes.iter().map(|k| k.len()).max().unwrap_or(0),
            max_qualified_key_len: 0,
            classes,
            toplevel_classes,
            project_sig_classes: HashSet::new(),
            qualified_project_sig_classes: HashSet::new(),
            core_stdlib_classes,
            stats_unattributed_classes: HashSet::new(),
            // The stub models no type aliases or interfaces (the ATM substrate
            // needs the real embedded RBS); empty keeps the accessors inert.
            type_alias_defs: HashMap::new(),
            type_alias_params: HashMap::new(),
            interface_method_names: HashMap::new(),
            interface_members: HashMap::new(),
            project_authored_interfaces: HashSet::new(),
            // ADR-0042 Slice 1: the stub models no qualified registry either —
            // empty keeps the new accessors conservatively inert (never
            // falsely `true`), same as the other ATM-substrate maps above.
            qualified: HashMap::new(),
            short_to_qualified: HashMap::new(),
            // The stub carries no RBS object-constant declarations.
            object_constants: HashMap::new(),
            constant_types: HashMap::new(),
            // The stub models no wider known-type set and synthesizes no
            // missing-type stubs.
            type_names: HashSet::new(),
            synthesized_type_names: HashSet::new(),
            conformance: conformance::ConformanceData::default(),
            definition_build_facts: DefinitionBuildFacts::default(),
            quarantined_signatures: Vec::new(),
            quarantine_incomplete: false,
            ancestors_memo: Mutex::new(HashMap::new()),
            method_memo: Mutex::new(HashMap::new()),
            extended_surface_memo: Mutex::default(),
            open_receivers: Vec::new(),
            receiver_surface_memo: Mutex::new(HashMap::new()),
        }
    }

    /// The signature source this data was built from (embedded / override /
    /// stub) — surfaced by `rigor doctor` (audit-R1).
    pub fn open_receiver(&self, class_name: &str) -> bool {
        let bare = class_name.strip_prefix("::").unwrap_or(class_name);
        self.open_receivers.contains(&bare)
    }

    pub fn source(&self) -> &RbsSource {
        &self.source
    }

    /// Whether `class_name` was INTRODUCED by project-`sig/` ingestion (ADR-0033)
    /// — declared in the project's own signatures and not already carried by a
    /// bundled (core/stdlib/plugin) RBS. The dispatch rules use this to witness an
    /// `X.new` instance-method typo on a project-authored class while staying
    /// lenient on a bundled stdlib/gem class. Always `false` when no `sig/` was
    /// ingested.
    pub fn is_project_sig_class(&self, class_name: &str) -> bool {
        self.project_sig_classes.contains(class_name)
    }

    /// ADR-0042 Slice 4: whether the QUALIFIED name `qname` (`Outer::Inner`)
    /// was INTRODUCED by project `sig/` ingestion — the qualified twin of
    /// [`Self::is_project_sig_class`], so a nested project-sig class's `.new`
    /// typo witnesses through the qualified path.
    pub fn is_qualified_project_sig_class(&self, qname: &str) -> bool {
        self.qualified_project_sig_classes.contains(qname)
    }

    /// upstream #2438 — `RbsLoader#memberless_project_class?`: every
    /// declaration of `qname` is the project's own `sig/` decl AND none
    /// declares a surface member. The reference computes project-authorship
    /// per decl and then reads the decls; the port's
    /// `qualified_project_sig_classes` is the INTRODUCED set (a bundled
    /// name reopened in `sig/` was already in the qualified registry — not
    /// authored — and so is not here, exactly like the reference's
    /// `project_authored_entry?`), and the merged entry's member-less
    /// surface test covers the "no decl declares a member" half.
    pub fn memberless_project_class(&self, qname: &str) -> bool {
        self.qualified_project_sig_classes.contains(qname)
            && self.qualified.get(qname).is_some_and(|e| e.memberless())
    }

    /// `memberless_project_classes[qname]` — the written superclass a
    /// member-less project declaration records, resolved to a qualified
    /// key (the raw, possibly `::`-rooted, spelling when it cannot be
    /// resolved — the caller's `discovered_classes` read treats an
    /// unresolvable name and a non-project one the same).
    pub fn memberless_project_superclass(&self, qname: &str) -> Option<&'static str> {
        if !self.memberless_project_class(qname) {
            return None;
        }
        let (w, ctx) = self.qualified.get(qname)?.superclass_written.as_ref()?;
        Some(self.resolve_written_ref(w, ctx).unwrap_or(w))
    }

    /// Issue #287: the reconstructed definition-build failure facts.
    pub fn definition_build_facts(&self) -> &DefinitionBuildFacts {
        &self.definition_build_facts
    }

    /// Issue #3541 — the instance ancestor chain `instance_declaration`
    /// resolves through (the qualified chain for a project-sig class), with
    /// the class itself included; empty for an unknown or unbuildable class.
    pub fn instance_ancestor_names(&self, class_name: &str) -> Vec<&'static str> {
        let bare = class_name.strip_prefix("::").unwrap_or(class_name);
        if self.prefers_qualified_return(bare) {
            let (chain, complete) = self.qualified_ancestors(bare);
            if complete {
                chain
            } else {
                Vec::new()
            }
        } else {
            self.ancestor_names(bare).unwrap_or_default()
        }
    }

    /// Issue #3541 (ADR-135 WD4) — true when `class_name`'s instance method
    /// `method` is declared WHOLE by signatures outside the rbs gem's
    /// `core/`/`stdlib/` trees and outside Rigor's `core_overlay/` (a
    /// project, plugin, gem or collection signature). False for a method the
    /// class does not answer. Mirrors `RbsLoader::ReceiverSurface`.
    pub fn instance_method_declared_outside_core(&self, class_name: &str, method: &str) -> bool {
        let bare = class_name.strip_prefix("::").unwrap_or(class_name);
        if let Some(kept) = self.receiver_surface_memo.lock().unwrap().get(bare) {
            return kept.contains(method);
        }
        let built = self.build_outside_core_methods(bare);
        let contains = built.contains(method);
        self.receiver_surface_memo
            .lock()
            .unwrap()
            .insert(intern(bare), built);
        contains
    }

    fn build_outside_core_methods(&self, class_name: &str) -> HashSet<&'static str> {
        let mut names = HashSet::new();
        // Resolve through the same chain/table pair as `instance_declaration`:
        // a project-sig class uses the qualified table, a core class the
        // short-key table.
        let (chain, complete, table) = if self.prefers_qualified_return(class_name) {
            let (chain, complete) = self.qualified_ancestors(class_name);
            (chain, complete, &self.qualified)
        } else {
            let (chain, complete) = self.ancestors(class_name);
            (chain, complete, &self.classes)
        };
        if !complete {
            return names;
        }
        // MRO-first: the FIRST ancestor declaring a name is the effective
        // definition owner (as `instance_declaration` resolves it). Its
        // declaration-source attribution decides whether the method counts as
        // declared outside core.
        let mut resolved: HashSet<&'static str> = HashSet::new();
        for anc in chain {
            let Some(entry) = table.get(anc) else {
                continue;
            };
            for name in entry
                .methods
                .keys()
                .chain(entry.aliases.keys())
                .chain(entry.attr_methods.iter())
                .copied()
            {
                if !resolved.insert(name) {
                    continue;
                }
                if entry.instance_source_outside_core.get(&name).copied() == Some(true) {
                    names.insert(name);
                }
            }
        }
        names
    }

    /// Upstream #3837/#3860: the project/collection signature files
    /// quarantined this run, parse list first then collision/`use` list.
    pub fn quarantined_signatures(&self) -> &[QuarantinedSignature] {
        &self.quarantined_signatures
    }

    /// Whether a signature file could not be proven readable the way the
    /// reference reads it — the run-level quarantine row declines.
    pub fn quarantine_incomplete(&self) -> bool {
        self.quarantine_incomplete
    }

    /// How many distinct classes the loaded RBS surface registered. A coarse
    /// coverage signal for `rigor doctor`.
    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    /// The `env.class_decls.size` analogue — every loaded class/module
    /// declaration keyed by its QUALIFIED name, so nested declarations
    /// (`CGI::Util`) count apart from their leaf (`Util`), unlike
    /// [`Self::class_count`]'s merged short keys — PLUS the
    /// [`gem_sig_census`] names: the class decls the reference's
    /// `DEFAULT_LIBRARIES` pulls from the `prism`/`rbs`/`rdoc` gems' own
    /// `sig/` trees, which this build deliberately does not ingest
    /// (`vendor/rbs/PROVENANCE.md`). They join the telemetry count only
    /// — the analysis surface is untouched. Backs the `RBS classes
    /// available` line of the `check` run-stats summary (rigor-rs#502).
    pub fn class_decl_count(&self) -> usize {
        let mut n = self.qualified.len();
        for &name in crate::gem_sig_census::GEM_SIG_DECL_NAMES {
            if !self.qualified.contains_key(name) {
                n += 1;
            }
        }
        n
    }

    /// The project-`sig/` share of [`Self::class_decl_count`] — the qualified
    /// names the project `signature_paths:` INTRODUCED. The reference's
    /// `RunStats.partition_classes` counts a class toward `project sig/` when
    /// its PRIMARY declaration's source path lives under `signature_paths:`;
    /// a `sig/` file reopening a bundled class keeps the bundled primary
    /// (measured: `sig/class String` reports project `0`), which is exactly
    /// the introduced-only set this returns.
    ///
    /// Issue #159: less the classes whose first declaring file the
    /// reference's prefix test does not attribute to a configured path (see
    /// `stats_unattributed_classes`).
    pub fn project_sig_class_decl_count(&self) -> usize {
        self.qualified_project_sig_classes
            .iter()
            .filter(|k| !self.stats_unattributed_classes.contains(*k))
            .count()
    }
}

/// The flattened interface name and signature tables [`Builder::finish`] hands
/// back.
type InterfaceTables = (
    HashMap<&'static str, Vec<&'static str>>,
    HashMap<&'static str, Arc<InterfaceMembers>>,
);

/// What [`Builder::finish`] hands back: the per-class map, the genuine-top-level
/// name set, and the two ATM-substrate global tables (type aliases + interface
/// method names). A named alias keeps the `finish` signature readable
/// (`clippy::type_complexity`).
type BuiltData = (
    HashMap<&'static str, ClassEntry>,
    HashSet<&'static str>,
    HashMap<&'static str, RetainedParamType>,
    HashMap<&'static str, Vec<&'static str>>,
    HashMap<&'static str, Vec<&'static str>>,
    HashMap<&'static str, Arc<InterfaceMembers>>,
    HashMap<&'static str, ClassEntry>,
    HashMap<&'static str, Vec<&'static str>>,
    HashMap<&'static str, &'static str>,
    HashMap<&'static str, RbsConstantShape>,
    HashSet<&'static str>,
    HashSet<&'static str>,
    HashSet<&'static str>,
);

/// The signature-bearing half of a flattened interface definition: the same
/// per-method tables [`ClassEntry`] carries for a class/module instance side,
/// populated by [`Builder::flatten_interface_methods`] so a module self-type
/// that names an interface (`module A : _I`) resolves an alias's return type
/// and arity just like a class self-type does. `owners` maps each flattened
/// method (aliases included) back to the interface key whose member contexts
/// resolve its stored return-type spelling.
#[derive(Clone, Default)]
struct InterfaceMembers {
    methods: HashMap<&'static str, StoredMethodDef>,
    method_overloads: HashMap<&'static str, Vec<OverloadSignature>>,
    tuple_returns: HashMap<&'static str, Vec<RbsReturnShape>>,
    block_returns: HashMap<&'static str, &'static str>,
    block_free_returns: HashMap<&'static str, &'static str>,
    void_methods: HashSet<&'static str>,
    bot_methods: HashSet<&'static str>,
    owners: HashMap<&'static str, &'static str>,
    /// The interface's inner lexical member contexts (project signatures) /
    /// the bundled resolver's empty contexts, matching `ClassEntry::member_ctxs`.
    member_ctxs: Vec<Vec<&'static str>>,
    project: bool,
}

/// One ingested `interface` declaration before flattening its included
/// interfaces: its own declared method names, the `include` members as
/// `(written name, enclosing context)` pairs, and its instance aliases
/// (rigor-rs#1252). Flattened over included interfaces and aliases by
/// [`Self::finish`] into [`CoreData::interface_method_names`] and
/// [`CoreData::interface_members`].
#[derive(Clone, Default)]
struct RawInterface {
    own_methods: Vec<&'static str>,
    includes: Vec<(&'static str, Vec<&'static str>)>,
    aliases: Vec<(&'static str, &'static str)>,
    /// `(new, old, file)` for each project-phase instance alias declaration,
    /// so an `UnknownMethodAliasError` raised while importing the interface
    /// into a class/module can name the alias's source file.
    alias_files: Vec<(&'static str, &'static str, &'static str)>,
    /// rigor-rs#1385: declared type-parameter count and required (no-default)
    /// count, for `InvalidTypeApplicationError.check2!` on a module self-type.
    decl_type_params: usize,
    type_param_required: usize,
    /// Own method/alias signatures, merged over included interfaces during
    /// flattening.
    members: InterfaceMembers,
}

/// One flattened interface method surface (rigor-rs#1252/#1281): the names in
/// emission order plus a set for O(1) membership checks, and the signature
/// tables read by module-self-type alias resolution.
#[derive(Default)]
struct InterfaceSurface {
    names: Vec<&'static str>,
    members: HashSet<&'static str>,
    signatures: Arc<InterfaceMembers>,
}

/// Merge one named member's signature tables from `src` into `dst`, replacing
/// every side slot (a method override must not inherit a stale `void`/tuple/
/// block flag from the member it replaced). `default_owner` names the
/// interface whose contexts resolve the stored return spelling when `src`
/// carries no explicit owner.
fn merge_interface_member(
    dst: &mut InterfaceMembers,
    name: &'static str,
    src: &InterfaceMembers,
    default_owner: &'static str,
) {
    if let Some(&slot) = src.methods.get(name) {
        dst.methods.insert(name, slot);
    } else {
        dst.methods.remove(name);
    }
    if let Some(ov) = src.method_overloads.get(name) {
        dst.method_overloads.insert(name, ov.clone());
    } else {
        dst.method_overloads.remove(name);
    }
    if let Some(shapes) = src.tuple_returns.get(name) {
        dst.tuple_returns.insert(name, shapes.clone());
    } else {
        dst.tuple_returns.remove(name);
    }
    if let Some(&ret) = src.block_returns.get(name) {
        dst.block_returns.insert(name, ret);
    } else {
        dst.block_returns.remove(name);
    }
    if let Some(&ret) = src.block_free_returns.get(name) {
        dst.block_free_returns.insert(name, ret);
    } else {
        dst.block_free_returns.remove(name);
    }
    if src.void_methods.contains(name) {
        dst.void_methods.insert(name);
    } else {
        dst.void_methods.remove(name);
    }
    if src.bot_methods.contains(name) {
        dst.bot_methods.insert(name);
    } else {
        dst.bot_methods.remove(name);
    }
    let owner = src.owners.get(name).copied().unwrap_or(default_owner);
    dst.owners.insert(name, owner);
}

impl InterfaceSurface {
    fn contains(&self, name: &str) -> bool {
        self.members.contains(name)
    }
}

/// rigor-rs#1281: memo shared across a batch of interface self-type checks.
/// `surfaces` stores the completed surface (`None` for a cyclic include graph,
/// a missing include, or an unresolved alias, which never depends on the query
/// that computed it). `visiting` is empty between top-level flatten calls.
#[derive(Default)]
struct InterfaceMemo {
    surfaces: HashMap<&'static str, Option<Arc<InterfaceSurface>>>,
    visiting: HashSet<&'static str>,
    /// Memo for a class/module self-type's `define_instance` validation when
    /// the receiver context is empty (the common root module case, including
    /// the implicit `Object` self-type of every module).
    preimport_empty: HashMap<&'static str, bool>,
    /// Modules whose self-type clauses already validated (their targets'
    /// `build_instance` succeeds and any interface flattens), so a repeated
    /// `define_instance` walk does not re-resolve them per path.
    self_types_ok: HashSet<&'static str>,
}

/// One surface already folded into the receiver's `definition.methods` while
/// simulating RBS's `DefinitionBuilder#define_instance` for alias resolution
/// (rigor-rs#1278).
#[derive(Clone, Copy)]
enum AliasProvider {
    /// The entry's own instance members (`methods` / `attr_methods` /
    /// `aliases`).
    Own(&'static str),
    /// A full `build_instance` method surface (a superclass, `Class` /
    /// `Module`'s instance surface, or a self-type's `build_instance`).
    Instance(&'static str),
    /// A `define_instance` contribution: own members plus included/prepended
    /// modules, without a superclass or self-types.
    DefineInstance(&'static str),
    /// A flattened interface surface.
    Interface(&'static str),
    /// A full `build_singleton0` method surface (a singleton superclass).
    Singleton(&'static str),
}

/// Accumulates parsed RBS declarations into per-class entries before flattening.
#[derive(Default)]
struct Builder {
    /// Issue #129: the `conforms-to` side walk (see [`conformance`]).
    conformance: conformance::ConformanceBuilder,
    /// Issue #159: qualified names a project file introduced while its glob
    /// spelling was under no configured signature path as spelled — see
    /// [`CoreData::project_sig_class_decl_count`].
    stats_unattributed_classes: HashSet<&'static str>,
    classes: HashMap<&'static str, ClassEntry>,
    /// Short names declared at GENUINE top level (empty namespace) in at least
    /// one declaration. Threaded out via [`Self::finish`] into
    /// [`CoreData::toplevel_classes`] (defect 2).
    toplevel_classes: HashSet<&'static str>,
    /// Short names whose superclass has been claimed by a GENUINE top-level
    /// declaration (`!nested && is_toplevel_name`). Because classes are keyed by
    /// SHORT name, a namespaced/nested class (`Psych::Exception < ::RuntimeError`)
    /// otherwise collapses onto a same-short-named top-level class (`Exception`)
    /// and its `< RuntimeError` wins first-write — a superclass CYCLE
    /// (`Exception → RuntimeError → StandardError → Exception`) that makes
    /// `class_ordering` return a spurious `Subclass` in BOTH directions. A
    /// top-level declaration's superclass (even an implicit `Object`, recorded as
    /// `None` here and defaulted in [`Self::finish`]) is authoritative for its
    /// short name; once claimed, a nested twin can no longer overwrite it. This
    /// mirrors the reference's namespace-aware RBS environment without giving up
    /// the deliberate short-name collapse used for method-existence leniency.
    super_claimed: HashSet<&'static str>,
    /// ATM substrate (Slice 1): global `type` alias defs, folded from every
    /// top-level AND nested `type X = ...` declaration. First write wins.
    type_alias_defs: HashMap<&'static str, RetainedParamType>,
    /// ATM substrate: global `type` alias declared type-parameter names
    /// (`type range[T] = ...` ⇒ `"range" → ["T"]`), parallel to
    /// `type_alias_defs` — the substitution names for a generic alias use site.
    type_alias_params: HashMap<&'static str, Vec<&'static str>>,
    /// ATM substrate (Slice 1): raw `interface` declarations, folded from every
    /// top-level AND nested `interface _X ... end` declaration (qualified and
    /// leaf keys, first write wins). Flattened over included interfaces by
    /// [`Self::finish`] into [`CoreData::interface_method_names`].
    interface_raw: HashMap<&'static str, RawInterface>,
    /// Issue #1522 (upstream #3597) — the qualified names of interfaces with
    /// at least one declaration from a project `signature_paths:` file, and
    /// with at least one declaration from any other source (bundled, plugin,
    /// collection). `finish` hands the difference to
    /// [`CoreData::project_authored_interfaces`].
    interface_project_declared: HashSet<&'static str>,
    interface_non_project_declared: HashSet<&'static str>,
    /// ADR-0042 Slice 1: the NEW qualified-key registry, keyed by
    /// [`qualified_name`] instead of the short leaf. Populated ALONGSIDE
    /// `classes` (every class/module ingest writes to BOTH); PURELY ADDITIVE —
    /// nothing reads this yet except the new `CoreData` accessors, and nothing
    /// existing writes to or reads from it. A qualified key never collides
    /// (each lexical nesting path is unique), so this is a simple union merge
    /// with no `super_claimed`/authoritative cycle-avoidance needed.
    qualified: HashMap<&'static str, ClassEntry>,
    /// ADR-0042 Slice 1: leaf (short) name -> the qualified keys that share it,
    /// in first-seen order (deduplicated). Lets [`CoreData::resolve_short_unambiguous`]
    /// tell an unambiguous short name (exactly one qualified key) from an
    /// ambiguous one (2+, e.g. `ERB::Util` and `CGI::Util` both share the leaf
    /// `"Util"`).
    short_to_qualified: HashMap<&'static str, Vec<&'static str>>,
    /// Collection-shape stage 2b: see [`CoreData::object_constants`].
    object_constants: HashMap<&'static str, &'static str>,
    /// rigor-rs#878: see [`CoreData::constant_types`].
    constant_types: HashMap<&'static str, RbsConstantShape>,
    /// Issue #168: the qualified name of EVERY declaration the env provides —
    /// classes, modules, interfaces, type aliases and class/module aliases —
    /// the `UseMap::Table.known_types` / `TypeNameResolver#all_names`
    /// analogue. Bundled and plugin files populate it through the normal
    /// ingest; project files contribute through the `ingest_project_dirs`
    /// pre-pass because `use Foo::*` expands against the WHOLE loaded set
    /// (the reference builds the table once over every source before
    /// resolving any of them). Synthesized missing-type stubs (the
    /// `stub_missing_referenced_types` pass) join the same set.
    known_type_names: HashSet<&'static str>,
    /// Issue #168: qualified names the missing-referenced-type stub pass
    /// SYNTHESIZED (a subset of `known_type_names` once the pass runs). The
    /// reference keeps exactly this set (`synthesized_type_names`) and treats
    /// a receiver typed by one as `Dynamic[top]` — the dispatch gates need it
    /// to keep a stub from ever witnessing a diagnostic.
    synthesized_type_names: HashSet<&'static str>,
    /// rigor-rs#811: the `TypeNameResolver` `aliases` table —
    /// `new_name qualified → (old_name as WRITTEN, the decl's lexical ctx)` —
    /// the map [`resolve_lexical_name`] normalises a class/module-alias
    /// segment through (`class Mutex = Thread::Mutex` ⇒ `"Mutex" →
    /// ("Thread::Mutex", [])`). Populated by the decl-name pre-pass and
    /// re-recorded at ingest, so a single-phase ingest path keeps working.
    class_alias_targets: HashMap<&'static str, (&'static str, Vec<&'static str>)>,
    /// rigor-rs#1388 finding 3: global names (`$stdout`) inserted by
    /// bundled/plugin ingest. `Environment#insert_rbs_decl` keys
    /// `global_decls` on the global's own name and raises
    /// `DuplicatedDeclarationError` on a second `$name`, which drops the
    /// whole project file. The project pre-pass is the only reader — this is
    /// not a resolver.
    global_names: HashSet<&'static str>,
    /// Which load phase the members being ingested belong to — the
    /// duplicate-member and plugin stand-down bookkeeping below keys on it.
    member_phase: MemberPhase,
    /// Issue #3541 — whether the source currently being ingested sits OUTSIDE
    /// the rbs gem's `core/` and `stdlib/` trees and outside Rigor's
    /// `core_overlay/` (a project, plugin, gem or collection signature). Stamped
    /// onto each instance member's declaration provenance.
    decl_source_outside_core: bool,
    /// Upstream v0.4.7 (#2424): the `(class, method, singleton?)` keys the
    /// project's own `signature_paths:` files declare. A bundled plugin's
    /// member with one of these keys STANDS DOWN (is not ingested): the
    /// project's declaration binds.
    plugin_standdowns: HashSet<MemberKey>,
    /// The member keys project-phase (`sig/` + collection) declarations have
    /// declared so far, for the duplicate test of [`Self::member_keys_of`].
    project_member_keys: HashSet<MemberKey>,
    /// `(class, singleton?)` sides whose definition the reference cannot build
    /// because a project-phase member REDECLARES a key another declaration of
    /// the same class already made (`RBS::DuplicatedMethodDefinitionError`):
    /// two `sig/` files both `def a`, or a `sig/` `def upcase` on `String`.
    dup_unbuildable: HashSet<(&'static str, bool)>,
    /// rigor-rs#482: the `(class, method, singleton?)` keys a project-sig
    /// overloading reopen (`def m: … | ...`) wrote. One no load declares an
    /// original for fails the class's build on the reference
    /// (`RBS::InvalidOverloadMethodError`), like a duplicate.
    project_overloads: Vec<(&'static str, &'static str, bool)>,
    /// `core_root:` mode (upstream v0.4.7, #2517) — the bookkeeping
    /// [`Builder::core_health_failures`] reads. Off (and empty) otherwise.
    core_health: Option<Box<CoreHealth>>,
    /// Issue #287: per-clause provenance for the project/collection phase,
    /// used to reconstruct the reference's `definition-build-failed` tuples.
    definition_tracking: DefinitionTracking,
    /// Upstream #3837/#3860: parse-quarantined project/collection files
    /// (absolute path → note), sorted by path.
    parse_quarantined: BTreeMap<&'static str, String>,
    /// Upstream #3837/#3860: insert-collision and unresolvable-`use`
    /// quarantined project/collection files (absolute path → note), sorted.
    collision_quarantined: BTreeMap<&'static str, String>,
    /// A signature file the port cannot prove the reference reads the same
    /// way: the row must decline rather than print an unproven list.
    quarantine_incomplete: bool,
}

/// One written type clause plus the absolute file that carried it. The
/// reference's definition-build exceptions locations are RBS buffers; keeping
/// the file beside the written spelling lets the run-level row print the same
/// `Conflicting signature file(s)` union without re-parsing the signatures.
#[derive(Clone, Debug)]
struct TrackedTypeClause {
    written: &'static str,
    ctx: Vec<&'static str>,
    file: &'static str,
}

/// rigor-rs#1402: the reference's `rbs.coverage.definition-build-failed` tuple
/// for an interface alias that cannot resolve while a class/module is built.
#[derive(Clone)]
struct InterfaceAliasFailure {
    error_class: &'static str,
    member: &'static str,
    files: Vec<&'static str>,
}

/// Why importing one interface into a class/module (or a module self-type)
/// failed while simulating RBS's `import_methods` / `define_interface`.
#[derive(Clone, Copy)]
enum InterfaceImportFailure {
    UnknownMethodAlias {
        interface: &'static str,
        new_name: &'static str,
        old_name: &'static str,
    },
    AliasCycle,
    RecursiveAncestor,
    MissingInclude,
}

/// Issue #287: provenance the merged [`ClassEntry`] tables cannot retain.
/// Only project/collection files are recorded; bundled declarations have no
/// project-relative path the reference's row can print in the same form.
#[derive(Default)]
struct DefinitionTracking {
    /// Every explicit superclass clause (`class C < B`), in ingest order.
    superclass_clauses: HashMap<&'static str, Vec<TrackedTypeClause>>,
    /// Every `include` / `prepend` clause.
    mixin_clauses: HashMap<&'static str, Vec<TrackedTypeClause>>,
    /// Every `extend` clause (a singleton-side mixin in RBS).
    extend_clauses: HashMap<&'static str, Vec<TrackedTypeClause>>,
    /// Every module self-type clause (`module M : X`).
    selftype_clauses: HashMap<&'static str, Vec<TrackedTypeClause>>,
    /// Project files each method member key was declared in.
    member_files: HashMap<MemberKey, Vec<&'static str>>,
    /// Member keys whose redeclaration the project phase observed.
    duplicate_keys: HashSet<MemberKey>,
    /// The subset of `duplicate_keys` whose colliding declarations are all
    /// project/collection members (so their file union is fully known).
    duplicate_exact_keys: HashSet<MemberKey>,
    /// Overloading reopens with no original (`InvalidOverloadMethodError`).
    invalid_overload_keys: HashSet<MemberKey>,
    /// Issue #1105: every project-phase type application (superclass,
    /// mixin, module self-type) with its argument count and spelling.
    type_apps: Vec<TrackedTypeApp>,
    /// Issue #1105: `(class, variable, class-instance?)` for every plain
    /// `@x` / `self.@x` member the project phase declared.
    ivar_keys: HashSet<(&'static str, &'static str, bool)>,
    /// Issue #1105: `(class, new name, old name, singleton?)` for every
    /// project-phase `alias` member.
    alias_decls: Vec<(&'static str, &'static str, &'static str, bool)>,
    /// Issue #1105: `(class, singleton side?)` whose definition build fails
    /// in a shape this slice detects but cannot print (the run-level row
    /// declines on them).
    structural_unsupported: HashSet<(&'static str, bool)>,
    /// rigor-rs#1278: definitions whose instance / singleton build fails on a
    /// project alias whose original no surface supplies. Computed per
    /// definition being built: a module's own failure stays, but an includer
    /// or extender that supplies the original builds.
    alias_failed_instance: HashSet<&'static str>,
    alias_failed_singleton: HashSet<&'static str>,
    /// rigor-rs#1402: `(class/module, singleton?)` whose build fails while
    /// importing an interface's alias (`UnknownMethodAliasError`), with the
    /// exact warning tuple the reference reports when the alias's project
    /// file is known.
    interface_alias_failures: HashMap<(&'static str, bool), InterfaceAliasFailure>,
    /// First project/collection declaration file of each class/module, and the
    /// first one carrying a superclass clause. `RBS::Environment::ClassEntry`
    /// picks `primary_decl` as the first declaration with a superclass (else
    /// the first declaration); `RecursiveAncestorError`'s location is that
    /// declaration's file.
    decl_first_file: HashMap<&'static str, &'static str>,
    decl_super_file: HashMap<&'static str, &'static str>,
    /// rigor-rs#1320: member-level type references project declarations wrote,
    /// kept apart from the bundled entries' refs so the unresolved-name build
    /// failure can be attributed to the project reopen that introduced it.
    member_type_refs: HashMap<&'static str, Vec<TrackedTypeRef>>,
    /// rigor-rs#1320: the first unresolved project member reference per
    /// pre-existing class/module — a `NoTypeFoundError` that fails its build.
    unresolved_type_failures: HashMap<&'static str, UnresolvedTypeFailure>,
}

/// rigor-rs#1320: one project-phase member-level type reference with the
/// source position the reference's `NoTypeFoundError` location names.
#[derive(Clone, Debug)]
struct TrackedTypeRef {
    written: &'static str,
    ctx: Vec<&'static str>,
    file: &'static str,
    /// The file's interned RBS source (one shared copy per file), kept so the
    /// `RBS::Location#to_s` position is rendered only for the reference that
    /// ends up failing the build.
    code: &'static str,
    start: i32,
    end: i32,
    /// `true` for an instance-side reference (method/attribute signature,
    /// superclass/self-type/include/prepend argument); `false` for an
    /// `extend` argument, which only the singleton build validates.
    instance_side: bool,
    /// Traversal priority: variance-validated member types first, then the
    /// argument-presence checks, then the singleton-only `extend` args.
    priority: u8,
}

/// rigor-rs#1320: the classes/modules split the unresolved-reference pass
/// reports for the post-`finish` neutralisation.
#[derive(Default)]
struct UnresolvedProjectFailures {
    instance_classes: Vec<&'static str>,
    instance_modules: Vec<&'static str>,
    singleton_only: Vec<&'static str>,
}

/// rigor-rs#1320: one class/module whose own definition build fails with
/// `RBS::NoTypeFoundError` on an unresolved project member reference.
#[derive(Clone, Debug)]
struct UnresolvedTypeFailure {
    member: &'static str,
    token: &'static str,
    location: &'static str,
    file: &'static str,
}

/// Issue #1105: where a project-phase type application sits. RBS checks the
/// argument count of each (`InvalidTypeApplicationError`); an `extend` is
/// the only singleton-side one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypeAppKind {
    Superclass,
    Mixin,
    SelfType,
    Extend,
}

/// Issue #1105: one project-phase type application as written.
#[derive(Clone, Debug)]
struct TrackedTypeApp {
    kind: TypeAppKind,
    qual: &'static str,
    written: &'static str,
    ctx: Vec<&'static str>,
    argc: usize,
    /// The arguments' source text with whitespace removed — compared, not
    /// printed (superclass mismatch over type arguments).
    args: String,
}

/// Issue #1105: a type application's argument count and whitespace-free
/// source spelling.
fn type_app_args(args: ruby_rbs::node::NodeList<'_>, code: &str) -> (usize, String) {
    let mut argc = 0;
    let mut text = String::new();
    for arg in args.iter() {
        argc += 1;
        if !text.is_empty() {
            text.push(',');
        }
        text.extend(node_written_form(&arg, code).chars().filter(|c| !c.is_whitespace()));
    }
    (argc, text)
}

/// Issue #1105: the required (no-default) count of a declaration's type
/// parameters.
fn required_type_params(params: ruby_rbs::node::NodeList<'_>) -> usize {
    params
        .iter()
        .filter(|p| !matches!(p, Node::TypeParam(tp) if tp.default_type().is_some()))
        .count()
}

/// The declaration's type-parameter names in order (`class Array[E]` ⇒
/// `["E"]`). Empty names are impossible in valid RBS but decline defensively,
/// matching `method_type_param_bounds`.
fn type_param_names(params: ruby_rbs::node::NodeList<'_>) -> Vec<&'static str> {
    params
        .iter()
        .filter_map(|p| {
            let Node::TypeParam(tp) = p else {
                return None;
            };
            let name = tp.name();
            (!name.as_str().is_empty()).then(|| intern(name.as_str()))
        })
        .collect()
}

/// What a supplied `core_root:` core needs checked that the embedded core
/// (built cleanly by the reference) never does: every type a method signature
/// names, every overloading `def m: ... | ...` having an original, and no
/// member declared twice. Keys are qualified class names.
#[derive(Default)]
struct CoreHealth {
    /// Type names each class's method signatures (every kind, `initialize`
    /// included) reference, beside `ClassEntry::referenced_type_names`.
    method_refs: HashMap<&'static str, Vec<&'static str>>,
    /// Non-overloading member keys already declared.
    originals: HashSet<MemberKey>,
    /// Keys an overloading `def` continued.
    overloads: HashSet<MemberKey>,
    /// Classes a duplicated non-overloading member already failed.
    duplicated: HashSet<&'static str>,
    /// Set when a type the EMBEDDED core declares reaches the environment
    /// only through stdlib / overlay reopens (the supplied core lacks its
    /// primary declaration — see [`Builder::core_health_failures`]).
    core_gap: bool,
}

/// `(qualified class, member name, singleton side?)` — one method key an RBS
/// member contributes to a definition build (the reference's
/// `MemberConsistency.member_method_keys`).
type MemberKey = (&'static str, &'static str, bool);

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum MemberPhase {
    #[default]
    Bundled,
    Plugin,
    Project,
}

impl Builder {
    /// The project/collection file currently being ingested, if any.
    fn current_definition_file(&self) -> Option<&'static str> {
        self.conformance.current_source_file()
    }

    /// Record one project/collection type clause for the definition-build
    /// failure classifier. `file` comes from [`Self::current_definition_file`];
    /// keeping this associated helper receiverless avoids borrowing the builder
    /// and one of its fields mutably at once.
    fn track_clause_in(
        table: &mut HashMap<&'static str, Vec<TrackedTypeClause>>,
        qual: &'static str,
        written: &'static str,
        ctx: &[&'static str],
        file: Option<&'static str>,
    ) {
        let Some(file) = file else {
            return;
        };
        let clause = TrackedTypeClause { written, ctx: ctx.to_vec(), file };
        let clauses = table.entry(qual).or_default();
        if !clauses.iter().any(|c| {
            c.written == clause.written && c.ctx == clause.ctx && c.file == clause.file
        }) {
            clauses.push(clause);
        }
    }

    /// Issue #1105: record one project-phase type application.
    fn track_type_app(
        &mut self,
        kind: TypeAppKind,
        qual: &'static str,
        written: &'static str,
        ctx: &[&'static str],
        (argc, args): (usize, String),
    ) {
        if self.member_phase != MemberPhase::Project {
            return;
        }
        self.definition_tracking.type_apps.push(TrackedTypeApp {
            kind,
            qual,
            written,
            ctx: ctx.to_vec(),
            argc,
            args,
        });
    }

    /// rigor-rs#1320: record the project-phase member-level type references of
    /// one declaration, with the source position the reference's
    /// `NoTypeFoundError` location names.
    fn track_project_type_refs(
        &mut self,
        qual: Option<&'static str>,
        refs: &[TypeNodeRef],
        ctx: &[&'static str],
        code: &'static str,
        instance_side: bool,
        priority: u8,
    ) {
        if self.member_phase != MemberPhase::Project {
            return;
        }
        let Some(qual) = qual else { return };
        let Some(file) = self.current_definition_file() else {
            return;
        };
        if refs.is_empty() {
            return;
        }
        let entries = self.definition_tracking.member_type_refs.entry(qual).or_default();
        for r in refs {
            entries.push(TrackedTypeRef {
                written: r.name,
                ctx: ctx.to_vec(),
                file,
                code,
                start: r.start,
                end: r.end,
                instance_side,
                priority,
            });
        }
    }

    /// Record the project/collection file carrying one member key.
    fn track_member_file(&mut self, key: MemberKey) {
        let Some(file) = self.current_definition_file() else {
            return;
        };
        let files = self.definition_tracking.member_files.entry(key).or_default();
        if !files.contains(&file) {
            files.push(file);
        }
    }

    /// The method keys `member` contributes on class `qual`: a non-overloading
    /// `def` (both sides for `self?`), an attribute's reader/writer names and
    /// an alias's new name. An overloading `def m: ... | ...` contributes none
    /// (rbs files it under `overloads`, composing with an existing `def`).
    fn member_keys_of(qual: &'static str, member: &Node<'_>) -> Vec<MemberKey> {
        let attr = |name: &str, kind: AttributeKind, r: bool, w: bool| {
            let single = kind == AttributeKind::Singleton;
            let mut v = Vec::new();
            if r {
                v.push((qual, intern(name), single));
            }
            if w {
                v.push((qual, intern(&format!("{name}=")), single));
            }
            v
        };
        match member {
            Node::MethodDefinition(md) if !md.overloading() => {
                let n = intern(md.name().as_str());
                match md.kind() {
                    MethodDefinitionKind::Instance => vec![(qual, n, false)],
                    MethodDefinitionKind::Singleton => vec![(qual, n, true)],
                    MethodDefinitionKind::SingletonInstance => {
                        vec![(qual, n, false), (qual, n, true)]
                    }
                }
            }
            Node::AttrReader(a) => attr(a.name().as_str(), a.kind(), true, false),
            Node::AttrWriter(a) => attr(a.name().as_str(), a.kind(), false, true),
            Node::AttrAccessor(a) => attr(a.name().as_str(), a.kind(), true, true),
            Node::Alias(a) => vec![(
                qual,
                intern(a.new_name().as_str()),
                matches!(a.kind(), AliasKind::Singleton),
            )],
            _ => Vec::new(),
        }
    }

    /// Phase bookkeeping for one class-body member, BEFORE it is ingested.
    /// Returns `false` when the member must be skipped (a plugin member the
    /// project's own sig declares — #2424). In the project phase it records a
    /// redeclared key as a duplicate (see [`Self::dup_unbuildable`]); `entry`
    /// is irrelevant there because every earlier member of this declaration
    /// is already in `project_member_keys`.
    fn admit_member(&mut self, qual: Option<&'static str>, member: &Node<'_>) -> bool {
        let Some(qual) = qual else {
            return true;
        };
        if let Some(h) = self.core_health.as_deref_mut() {
            // Plugin and project members ride their own rules below; the
            // core-health record covers the bundled load (core + stdlib +
            // overlay) only.
            if self.member_phase == MemberPhase::Bundled {
                if let Node::MethodDefinition(md) = member {
                    if md.overloading() {
                        let n = intern(md.name().as_str());
                        h.overloads.insert((qual, n, false));
                        h.overloads.insert((qual, n, true));
                    }
                }
                for key in Self::member_keys_of(qual, member) {
                    if !h.originals.insert(key) {
                        h.duplicated.insert(qual);
                    }
                }
            }
            if let Node::MethodDefinition(md) = member {
                let written = FileSigCtx {
                    root_only: false,
                    use_map: HashMap::new(),
                    bad_wildcard: false,
                };
                let mut names = Vec::new();
                for ov in md.overloads().iter() {
                    if let Node::MethodDefinitionOverload(ovn) = ov {
                        if let Node::MethodType(mt) = ovn.method_type() {
                            // A blank per-file ctx keeps each name as
                            // WRITTEN (`Thread::Backtrace::Location`), not
                            // the bare leaf the `None` ctx records.
                            collect_method_type_names(&mt, Some(&written), &mut names);
                        }
                    }
                }
                h.method_refs.entry(qual).or_default().extend(names);
            }
        }
        match self.member_phase {
            MemberPhase::Bundled => true,
            MemberPhase::Plugin => {
                let keys = Self::member_keys_of(qual, member);
                // Every key must stand down; a half-taken `self?`/accessor keeps
                // the plugin member (the status quo).
                keys.is_empty() || !keys.iter().all(|k| self.plugin_standdowns.contains(k))
            }
            MemberPhase::Project => {
                for key in Self::member_keys_of(qual, member) {
                    let (_, name, single) = key;
                    let project_prior = self.project_member_keys.contains(&key);
                    let prior = project_prior
                        || self.qualified.get(qual).is_some_and(|e| {
                            if single {
                                (e.singleton_methods.contains_key(name)
                                    && !e.overload_pending.contains_key(&(name, true)))
                                    || e.singleton_attr_methods.contains(name)
                                    || e.singleton_aliases.contains_key(name)
                            } else {
                                (e.methods.contains_key(name)
                                    && !e.overload_pending.contains_key(&(name, false)))
                                    || e.attr_methods.contains(name)
                                    || e.aliases.contains_key(name)
                            }
                        });
                    if prior {
                        self.dup_unbuildable.insert((qual, single));
                        self.definition_tracking.duplicate_keys.insert(key);
                        // A collision with a bundled/plugin declaration is a
                        // real failure, but the port does not retain the earlier
                        // source path needed for the reference's file union.
                        // Only an all-project collision is exact enough to print.
                        if project_prior {
                            self.definition_tracking.duplicate_exact_keys.insert(key);
                        }
                    }
                    self.project_member_keys.insert(key);
                    self.track_member_file(key);
                }
                true
            }
        }
    }

    /// `core_root:` mode: the qualified classes whose definition the
    /// reference cannot build over the supplied core — an interface or alias
    /// a signature names that nothing declares (`RBS::NoTypeFoundError`), an overloading `def` with
    /// no original (`InvalidOverloadMethodError`), a member declared twice,
    /// or an unresolvable superclass / mixin — closed over the ancestor
    /// relation (a class inheriting or mixing in a failed one fails too).
    /// Deliberately a SUPERSET of the reference's failures: every class in
    /// it is declined, never witnessed.
    fn core_health_failures(&self) -> HashSet<&'static str> {
        let Some(h) = self.core_health.as_deref() else {
            return HashSet::new();
        };
        let resolves = |name: &str, entry: &ClassEntry| {
            entry.member_ctxs.iter().any(|c| self.resolve_type_name_rbs(name, c).is_some())
                || self.resolve_type_name_rbs(name, &[]).is_some()
        };
        // A CLASS a signature names that nothing declares does not fail the
        // naming class's build by itself, but the reference's behaviour over
        // such a core is not modelled class by class (removing `class.rbs`,
        // `encoding.rbs` or `regexp.rbs` silences classes no rule here
        // reaches): decline everything. A complete core (rbs 3.4 / 3.10 /
        // 4.2) names no undeclared class.
        let class_missing = h.core_gap || self.qualified.iter().any(|(&qual, entry)| {
            h.method_refs.get(qual).into_iter().flatten().any(|n| {
                let leaf = n.rsplit("::").next().unwrap_or(n);
                leaf.starts_with(|c: char| c.is_ascii_uppercase()) && !resolves(n, entry)
            })
        });
        if class_missing {
            return self.qualified.keys().copied().collect();
        }
        let mut direct: HashSet<&'static str> = h.duplicated.clone();
        // A module mixed into `Object` / `BasicObject` with no declared
        // self-type takes the implicit `Object` self-type, whose ancestors
        // include the module again: `RecursiveAncestorError` (a core without
        // `kernel.rbs`, whose `module Kernel : BasicObject` is the only
        // declaration giving one). Every class inherits the failure.
        for root in ["BasicObject", "Object"] {
            let Some(entry) = self.qualified.get(root) else {
                continue;
            };
            for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                let bare = self
                    .resolve_type_name_rbs(w, ctx)
                    .and_then(|m| self.qualified.get(m))
                    .is_some_and(|m| m.is_module && m.self_types_written.is_empty());
                if bare {
                    direct.insert(root);
                }
            }
        }
        for (&qual, entry) in &self.qualified {
            // Only interface (`_ToS`, `Hash::_Pair`) and type-alias (`int`)
            // references fail the build; an undeclared CLASS named in a
            // signature does not (`Kernel#binding` without `binding.rbs`
            // still builds). The leaf's first character tells them apart.
            let mut refs = h.method_refs.get(qual).into_iter().flatten().filter(|n| {
                let leaf = n.rsplit("::").next().unwrap_or(n);
                leaf.starts_with(|c: char| c == '_' || c.is_ascii_lowercase())
            });
            if refs.any(|n| !resolves(n, entry)) {
                direct.insert(qual);
            }
        }
        // An overloading instance `def` continues an original declared on the
        // class or any ancestor; none anywhere is `InvalidOverloadMethodError`.
        // (Singleton-side continuations are not checked.)
        for &(qual, name, single) in &h.overloads {
            if single {
                continue;
            }
            let mut seen = HashSet::new();
            let mut stack = vec![qual];
            let mut found = false;
            while let Some(k) = stack.pop() {
                if !seen.insert(k) {
                    continue;
                }
                if h.originals.contains(&(k, name, false)) {
                    found = true;
                    break;
                }
                stack.extend(self.health_links(k).into_iter().flatten());
            }
            if !found {
                direct.insert(qual);
            }
        }
        // Close over ancestors (memoised DFS; a cycle reads as failed).
        let mut memo: HashMap<&'static str, bool> = HashMap::new();
        let keys: Vec<&'static str> = self.qualified.keys().copied().collect();
        for k in keys {
            self.health_failed(k, &direct, &mut memo, &mut HashSet::new());
        }
        memo.into_iter().filter(|&(_, f)| f).map(|(k, _)| k).collect()
    }

    /// The resolved superclass / include / prepend targets of `key` (`None`
    /// for one that resolves to nothing declared).
    /// Whether the types loaded so far name a type, superclass or mixin
    /// nothing loaded so far declares (see the `core_root:` load).
    fn core_health_failures_open(&self) -> bool {
        let Some(h) = self.core_health.as_deref() else {
            return false;
        };
        self.qualified.iter().any(|(&qual, entry)| {
            let named = h.method_refs.get(qual).into_iter().flatten().any(|n| {
                !entry.member_ctxs.iter().any(|c| self.resolve_type_name_rbs(n, c).is_some())
                    && self.resolve_type_name_rbs(n, &[]).is_none()
            });
            named || self.health_links(qual).iter().any(Option::is_none)
        })
    }

    /// rigor-rs#482 — fold every still-pending overloading reopen (one no
    /// declaration of its own class supplied an original for) into the
    /// nearest INHERITED original: the instance side walks the ancestor
    /// closure (superclass, includes, prepends, implicit `Object`); the
    /// singleton side walks the superclass chain's singleton members, then
    /// the instance members of `Class` (`Module` for a module) and their
    /// ancestors. A singleton `new` always has one (derived from
    /// `initialize`). Returns the `(class, method, singleton?)` keys with no
    /// original anywhere. The short-name map keeps existence only for a
    /// pending key.
    fn resolve_inherited_overloads(&mut self) -> HashSet<(&'static str, &'static str, bool)> {
        let pending: Vec<(&'static str, &'static str, bool)> = self
            .qualified
            .iter()
            .flat_map(|(&q, e)| e.overload_pending.keys().map(move |&(n, s)| (q, n, s)))
            .collect();
        let mut unresolved = HashSet::new();
        for (qual, name, single) in pending {
            let found = if single {
                self.inherited_singleton_slot(qual, name)
            } else {
                self.inherited_instance_slot(qual, name, false)
            };
            let Some(entry) = self.qualified.get_mut(qual) else { continue };
            if entry.overload_pending.remove(&(name, single)).is_some() && !single {
                entry.overload_only_instance.insert(name);
            }
            let map = if single { &mut entry.singleton_methods } else { &mut entry.methods };
            let Some(&reopen) = map.get(name) else { continue };
            match found {
                Some(orig) => {
                    map.insert(name, combine_overloading(orig, reopen));
                }
                None => {
                    unresolved.insert((qual, name, single));
                }
            }
        }
        // A top-level class's short slot takes the qualified answer; any
        // other short slot keeps existence only.
        let qualified = &self.qualified;
        for (&short, entry) in self.classes.iter_mut() {
            let pending = std::mem::take(&mut entry.overload_pending);
            for (name, single) in pending.into_keys() {
                if !single {
                    entry.overload_only_instance.insert(name);
                }
                let resolved = qualified.get(short).and_then(|q| {
                    if single { q.singleton_methods.get(name) } else { q.methods.get(name) }
                });
                let v = resolved.copied().unwrap_or((None, None, false));
                let map = if single { &mut entry.singleton_methods } else { &mut entry.methods };
                map.insert(name, v);
            }
        }
        unresolved
    }

    /// rigor-rs#1105: the project-phase declarations whose definition build
    /// fails on the reference in a shape the other passes do not see, as
    /// `(class, singleton side?)`. An instance-side failure takes the
    /// singleton side with it later (`health_failed`); descendants and
    /// includers decline through the unbuildable ancestor.
    ///
    /// * `SuperclassMismatchError`: two superclass clauses that differ in the
    ///   resolved name or in the written type arguments.
    /// * `InstanceVariableDuplicationError` / `ClassInstanceVariableDuplicationError`:
    ///   a plain `@x` (`self.@x`) declared twice or more in one class when no
    ///   ancestor declares it. RBS validates each insertion against the
    ///   previous one only when the variable's chain holds exactly those two
    ///   plain declarations, so an ancestor's `@x` ahead of them masks the
    ///   duplicate.
    /// * `InvalidTypeApplicationError`: a superclass, mixin or self-type
    ///   applied with an argument count outside the target's parameter
    ///   bounds (`extend` is singleton-side).
    /// * `UnknownMethodAliasError`: an alias whose original no visible
    ///   method surface declares.
    ///
    /// Each check errs toward reporting a failure: a false failure only makes
    /// the witnesses decline. Every class it reports, except a superclass
    /// mismatch between resolved names (already reconstructed exactly), joins
    /// `structural_unsupported`, so the run-level row declines rather than
    /// print a partial class list.
    fn structural_build_failures(&mut self) -> Vec<(&'static str, bool)> {
        let mut tracking = std::mem::take(&mut self.definition_tracking);
        let mut out: Vec<(&'static str, bool)> = Vec::new();
        let mut unsupported: HashSet<(&'static str, bool)> = HashSet::new();

        // Superclass mismatch.
        let mut supers: HashMap<&'static str, Vec<&TrackedTypeApp>> = HashMap::new();
        for app in tracking.type_apps.iter().filter(|a| a.kind == TypeAppKind::Superclass) {
            supers.entry(app.qual).or_default().push(app);
        }
        for (&qual, apps) in &supers {
            let mut keys: HashSet<(&'static str, &str)> = HashSet::new();
            let mut names: HashSet<&'static str> = HashSet::new();
            for app in apps {
                let resolved = self.resolve_type_name_rbs(app.written, &app.ctx);
                if let Some(t) = resolved {
                    names.insert(t);
                }
                keys.insert((resolved.unwrap_or(app.written), app.args.as_str()));
            }
            if keys.len() > 1 {
                out.push((qual, false));
                if names.len() <= 1 {
                    unsupported.insert((qual, false));
                }
            }
        }

        // rigor-rs#1336: an unresolved or wrong-kind mixin clause fails the
        // definition build on the reference (`NoMixinFoundError` /
        // `MixinClassError`). `compute_definition_build_facts` already
        // reconstructs the run-level row from the same clauses, but for a
        // reopened core class the entry itself must also be marked
        // unbuildable, so its signature tables cannot answer returns, arity,
        // overloads or void (`"x".shout` reads `Dynamic[top]` there).
        // Include / prepend failures take the instance side (and through
        // `health_failed` the singleton side too); an `extend` failure is
        // singleton-only, leaving the instance surface buildable.
        let resolve_header = |written: &str, ctx: &[&'static str]| {
            resolve_lexical_name(written, ctx, self)
        };
        let interface_target = |target: &str| {
            let leaf = target.rsplit("::").next().unwrap_or(target);
            leaf.starts_with('_')
                && !self.qualified.contains_key(target)
                && self.known_type_names.contains(target)
        };
        let mixin_fails = |clause: &TrackedTypeClause| {
            match resolve_header(clause.written, &clause.ctx) {
                Some(target) => match self.qualified.get(target) {
                    Some(entry) => !entry.is_module,
                    None => !interface_target(target),
                },
                None => true,
            }
        };
        for (qual, clauses) in &tracking.mixin_clauses {
            if clauses.iter().any(mixin_fails) {
                out.push((qual, false));
            }
        }
        for (qual, clauses) in &tracking.extend_clauses {
            if clauses.iter().any(mixin_fails) {
                out.push((qual, true));
            }
        }

        // rigor-rs#1385 section 4(a): a class whose superclass resolves to a
        // module fails both builds (`AncestorBuilder#one_instance_ancestors`
        // calls `InheritModuleError.check!`). The exact row is already
        // reconstructed by `compute_definition_build_facts` for direct module
        // superclasses, so only mark the entry unbuildable here; descendants
        // and self-typed modules inherit through the health links.
        for (&qual, entry) in &self.qualified {
            if entry.is_module {
                continue;
            }
            let Some((w, ctx)) = &entry.superclass_written else { continue };
            let Some(t) = self.resolve_header_ref(w, ctx) else { continue };
            if self.qualified.get(t).is_some_and(|e| e.is_module) {
                out.push((qual, false));
            }
        }

        // rigor-rs#1385 section 2(a): recursive instance ancestors written
        // through a class/module alias (`module M1; include L0; end;
        // module L0 = M1`, mutual includes, superclass cycles). RBS's
        // `AncestorBuilder#instance_ancestors` normalizes each header name
        // through the alias table and raises `RecursiveAncestorError` on a
        // back edge. `compute_definition_build_facts` already reconstructs
        // the direct form from the written links, but its CoreData walk does
        // not carry the alias table, so mark alias-involving cycles here.
        // Repeated/diamond links are not back edges and stay buildable; a
        // cycle with no alias edge is left to the existing facts path (its
        // exact warning row must not move).
        {
            let mut graph: HashMap<&'static str, Vec<(&'static str, bool)>> =
                HashMap::with_capacity(self.qualified.len());
            for (&qual, entry) in &self.qualified {
                let mut edges: Vec<(&'static str, bool)> = Vec::new();
                for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                    let Some(t) = self.resolve_header_ref(w, ctx) else { continue };
                    if !self.qualified.get(t).is_some_and(|e| e.is_module) {
                        continue;
                    }
                    let alias_used = self.resolve_type_name_rbs(w, ctx) != Some(t);
                    edges.push((t, alias_used));
                }
                if !entry.is_module {
                    if qual != "BasicObject" {
                        if let Some((w, ctx)) = &entry.superclass_written {
                            if let Some(t) = self.resolve_header_ref(w, ctx) {
                                if self.qualified.get(t).is_some_and(|e| !e.is_module) {
                                    let alias_used =
                                        self.resolve_type_name_rbs(w, ctx) != Some(t);
                                    edges.push((t, alias_used));
                                }
                            }
                        } else if let Some((&object, _)) =
                            self.qualified.get_key_value("Object")
                        {
                            edges.push((object, false));
                        }
                    }
                } else if entry.self_types_written.is_empty() {
                    if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                        edges.push((object, false));
                    }
                } else {
                    for (w, ctx) in &entry.self_types_written {
                        let leaf = w.rsplit("::").next().unwrap_or(w);
                        if leaf.starts_with('_') {
                            continue;
                        }
                        let Some(t) = self.resolve_header_ref(w, ctx) else { continue };
                        if !self.qualified.contains_key(t) {
                            continue;
                        }
                        let alias_used = self.resolve_type_name_rbs(w, ctx) != Some(t);
                        edges.push((t, alias_used));
                    }
                }
                graph.insert(qual, edges);
            }
            fn visit_cycle(
                node: &'static str,
                incoming_alias: bool,
                graph: &HashMap<&'static str, Vec<(&'static str, bool)>>,
                state: &mut HashMap<&'static str, u8>,
                stack: &mut Vec<(&'static str, bool)>,
                failed: &mut HashSet<&'static str>,
            ) {
                match state.get(node).copied().unwrap_or(0) {
                    2 => return,
                    1 => {
                        if let Some(pos) = stack.iter().rposition(|&(n, _)| n == node) {
                            let alias_in_cycle = incoming_alias
                                || stack[pos + 1..].iter().any(|&(_, alias)| alias);
                            if alias_in_cycle {
                                for &(n, _) in &stack[pos..] {
                                    failed.insert(n);
                                }
                            }
                        }
                        return;
                    }
                    _ => {}
                }
                state.insert(node, 1);
                stack.push((node, incoming_alias));
                if let Some(edges) = graph.get(node) {
                    for &(to, alias_used) in edges {
                        visit_cycle(to, alias_used, graph, state, stack, failed);
                    }
                }
                stack.pop();
                state.insert(node, 2);
            }
            let mut state: HashMap<&'static str, u8> = HashMap::new();
            let mut stack: Vec<(&'static str, bool)> = Vec::new();
            let mut cycle_failed: HashSet<&'static str> = HashSet::new();
            let mut keys: Vec<&'static str> = graph.keys().copied().collect();
            keys.sort_unstable();
            for key in keys {
                visit_cycle(
                    key,
                    false,
                    &graph,
                    &mut state,
                    &mut stack,
                    &mut cycle_failed,
                );
            }
            for qual in cycle_failed {
                out.push((qual, false));
            }
        }

        // Invalid type application.
        for app in &tracking.type_apps {
            let Some(target) = self.resolve_header_ref(app.written, &app.ctx) else {
                continue;
            };
            let (min, max) = if let Some(entry) = self.qualified.get(target) {
                let [max] = entry.decl_type_params[..] else { continue };
                (entry.type_param_required.unwrap_or(max).min(max), max)
            } else if let Some(raw) = self.interface_raw.get(target) {
                // rigor-rs#1385 section 3: `AncestorBuilder#one_instance_ancestors`
                // validates every module self-type's argument count with
                // `InvalidTypeApplicationError.check2!` (interfaces included).
                // Interface `include`/`extend`/`prepend` clauses are normalized
                // without that check, so only the self-type kind applies here.
                if app.kind != TypeAppKind::SelfType {
                    continue;
                }
                let max = raw.decl_type_params;
                (raw.type_param_required.min(max), max)
            } else {
                continue;
            };
            if app.argc < min || app.argc > max {
                let singleton = app.kind == TypeAppKind::Extend;
                out.push((app.qual, singleton));
                unsupported.insert((app.qual, singleton));
            }
        }

        // Duplicated (class-)instance variables.
        for &(qual, ivar, class_ivar) in &tracking.ivar_keys {
            let Some(entry) = self.qualified.get(qual) else { continue };
            let counts = if class_ivar { &entry.plain_civar_counts } else { &entry.plain_ivar_counts };
            if counts.get(ivar).copied().unwrap_or(0) < 2 {
                continue;
            }
            let inherited = if class_ivar {
                self.singleton_ancestor_declares_ivar(qual, ivar)
            } else {
                self.instance_ancestor_declares_ivar(qual, ivar)
            };
            if !inherited {
                out.push((qual, class_ivar));
                unsupported.insert((qual, class_ivar));
            }
        }

        // Recursive alias cycles over the class/module's OWN alias edges
        // (`RBS::RecursiveAliasDefinitionError`), detected before resolving
        // originals because every name in a cycle is itself a known alias key.
        // RBS's sorter follows only the declaration's own members, so an
        // inherited original does not break a cycle; a self-alias (`alias p p`)
        // is a singleton SCC and is not a failure by itself.
        let mut checked_alias_sides: HashSet<(&'static str, bool)> = HashSet::new();
        for &(qual, _new, _old, singleton) in &tracking.alias_decls {
            if !checked_alias_sides.insert((qual, singleton)) {
                continue;
            }
            let Some(entry) = self.qualified.get(qual) else { continue };
            let cyclic = if singleton {
                alias_cycle_over_own_edges(
                    entry.singleton_aliases.iter().map(|(&n, &o)| (n, o)),
                )
            } else {
                alias_cycle_over_own_edges(entry.aliases.iter().map(|(&n, &o)| (n, o)))
            };
            if cyclic {
                out.push((qual, singleton));
                unsupported.insert((qual, singleton));
            }
        }

        // A module's self-type clauses are validated by
        // `AncestorBuilder#one_instance_ancestors`: every clause must name a
        // declared class/module (after class/module alias normalization) or
        // interface, else `NoSelfTypeFoundError` fails the module's build —
        // and through it every includer/prepender/subclass. An interface whose
        // own definition fails to build (unknown alias original, alias cycle,
        // unresolvable/cyclic include) fails the module too.
        let mut interface_memo = InterfaceMemo::default();
        let mut interface_alias_failures: HashMap<(&'static str, bool), InterfaceAliasFailure> =
            HashMap::new();
        // rigor-rs#1402 (replaces the per-interface `flatten_interface_methods`
        // check of #1385 section 4(b)): RBS builds a class/module by importing
        // its interface mixins into the definition being built, so an alias
        // resolves against the receiver's accumulated methods (superclass,
        // earlier included modules) and in `all_interfaces` order (the
        // interface's own methods before its included interfaces' own methods).
        // `include`/`prepend` takes the instance side, `extend` the singleton.
        let mut quals: Vec<&'static str> = self.qualified.keys().copied().collect();
        quals.sort_unstable();
        for qual in quals {
            if let Some(failure) =
                self.interface_mixin_import_fails(qual, false, &mut interface_memo)
            {
                out.push((qual, false));
                if let Some(exact) = self.interface_import_failure_exact(qual, failure) {
                    interface_alias_failures.insert((qual, false), exact);
                }
            }
            if let Some(failure) =
                self.interface_mixin_import_fails(qual, true, &mut interface_memo)
            {
                out.push((qual, true));
                if let Some(exact) = self.interface_import_failure_exact(qual, failure) {
                    interface_alias_failures.insert((qual, true), exact);
                }
            }
        }
        for (&qual, entry) in &self.qualified {
            if !entry.is_module {
                continue;
            }
            for (idx, (w, ctx)) in entry.self_types_written.iter().enumerate() {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx) {
                    Some(target) if self.qualified.contains_key(target) => {}
                    Some(target)
                        if leaf.starts_with('_')
                            || self.interface_raw.contains_key(target) =>
                    {
                        let earlier = &entry.self_types_written[..idx];
                        let mut base_contains = |old: &'static str| {
                            self.self_type_base_contains(earlier, old, &mut interface_memo)
                        };
                        if let Some(failure) = self.interface_definition_import_fails(
                            target,
                            &mut base_contains,
                        ) {
                            out.push((qual, false));
                            match self.interface_import_failure_exact(qual, failure) {
                                Some(exact) => {
                                    interface_alias_failures.insert((qual, false), exact);
                                }
                                None => {
                                    unsupported.insert((qual, false));
                                }
                            }
                            break;
                        }
                        // `define_instance` also builds `self_type_methods`
                        // with standalone `build_interface(target)`, so an
                        // alias that only resolves against an earlier self-type
                        // still fails the module on the interface's own build.
                        let mut empty_base = |_old: &'static str| false;
                        if let Some(failure) = self.interface_definition_import_fails(
                            target,
                            &mut empty_base,
                        ) {
                            out.push((qual, false));
                            match self.interface_import_failure_exact(target, failure) {
                                Some(exact) => {
                                    interface_alias_failures.insert((qual, false), exact);
                                }
                                None => {
                                    unsupported.insert((qual, false));
                                }
                            }
                            break;
                        }
                    }
                    Some(target) if self.known_type_names.contains(target) => {
                        // A declared non-class/module/interface name (type
                        // alias) is not a valid self type; `compute_definition_
                        // build_facts` classifies it as unsupported.
                        out.push((qual, false));
                        break;
                    }
                    _ => {
                        // Unknown self-type (`NoSelfTypeFoundError`): the
                        // exact failure tuple is already reconstructed by
                        // `compute_definition_build_facts`; mark the build
                        // failed here without adding it to `unsupported` so
                        // that exact row is preserved.
                        out.push((qual, false));
                        break;
                    }
                }
            }
        }

        // Unknown alias originals (rigor-rs#1278). Checked per DEFINITION
        // being built, not once per module: the declaring module's own
        // failure stays, but an includer or extender retries the original
        // against the receiver surface it has already accumulated.
        let (alias_failed_instance, alias_failed_singleton) =
            self.alias_original_failures(&tracking, &mut interface_memo);

        tracking.alias_failed_instance = alias_failed_instance;
        tracking.alias_failed_singleton = alias_failed_singleton;
        tracking.interface_alias_failures = interface_alias_failures;
        self.definition_tracking = tracking;
        self.definition_tracking.structural_unsupported.extend(unsupported);
        out
    }

    /// rigor-rs#1320: find the pre-existing classes/modules whose project
    /// reopen references a type no loaded declaration provides. The reference's
    /// `stub_missing_referenced_types` only stubs references on classes whose
    /// PRIMARY declaration is a project file; a reopened core/stdlib/plugin
    /// class therefore reaches `DefinitionBuilder#build_instance` with the
    /// unresolved name and raises `RBS::NoTypeFoundError` (the class reads
    /// `Dynamic[top]`). Returns the split for neutralisation and records the
    /// exact failure tuple for the run-level row.
    fn unresolved_project_type_failures(
        &mut self,
        project_classes: &HashSet<&'static str>,
    ) -> UnresolvedProjectFailures {
        let refs_by_qual = std::mem::take(&mut self.definition_tracking.member_type_refs);
        let mut out = UnresolvedProjectFailures::default();
        let mut quals: Vec<&'static str> = refs_by_qual.keys().copied().collect();
        quals.sort_unstable();
        for qual in quals {
            if project_classes.contains(qual) {
                continue;
            }
            let Some(refs) = refs_by_qual.get(qual) else { continue };
            let mut best_instance: Option<(u8, usize, &TrackedTypeRef)> = None;
            let mut best_singleton: Option<(u8, usize, &TrackedTypeRef)> = None;
            for (idx, r) in refs.iter().enumerate() {
                if self.resolve_type_name_rbs(r.written, &r.ctx).is_some() {
                    continue;
                }
                let slot = if r.instance_side { &mut best_instance } else { &mut best_singleton };
                let key = (r.priority, idx);
                if slot.is_none_or(|(p, i, _)| key < (p, i)) {
                    *slot = Some((r.priority, idx, r));
                }
            }
            let Some((_, _, r)) = best_instance.or(best_singleton) else {
                continue;
            };
            let instance = best_instance.is_some();
            // Variance-validated member types (methods/attributes and
            // instance-side ancestor args) raise with the written name; the
            // singleton-only `extend` presence check raises with the
            // `absolute!`d spelling.
            let member = if r.priority != 2 || r.written.starts_with("::") {
                r.written
            } else {
                intern(&format!("::{}", r.written))
            };
            let token = member.strip_prefix("::").unwrap_or(member);
            if instance {
                self.definition_tracking.unresolved_type_failures.insert(
                    qual,
                    UnresolvedTypeFailure {
                        member,
                        token,
                        location: intern(&rbs_location_string(
                            r.file, r.code, r.start, r.end,
                        )),
                        file: r.file,
                    },
                );
                let is_module = self.qualified.get(qual).is_some_and(|e| e.is_module);
                if is_module {
                    out.instance_modules.push(qual);
                } else {
                    out.instance_classes.push(qual);
                }
            } else {
                out.singleton_only.push(qual);
            }
        }
        out
    }

    /// rigor-rs#1105: whether an ancestor of `qual` (superclass chain and
    /// mixins, `qual` excluded) declares a plain `@ivar`. An unresolvable link
    /// answers `false`: the class fails to build anyway.
    fn instance_ancestor_declares_ivar(&self, qual: &'static str, ivar: &'static str) -> bool {
        let mut seen: HashSet<&'static str> = HashSet::from([qual]);
        let mut queue: std::collections::VecDeque<&'static str> =
            self.health_links(qual).into_iter().flatten().collect();
        while let Some(k) = queue.pop_front() {
            if !seen.insert(k) {
                continue;
            }
            let Some(e) = self.qualified.get(k) else { continue };
            if e.plain_ivar_counts.contains_key(ivar) {
                return true;
            }
            queue.extend(self.health_links(k).into_iter().flatten());
        }
        false
    }

    /// The `self.@ivar` twin of [`Self::instance_ancestor_declares_ivar`]:
    /// a superclass's class-instance variable, or an extended module's
    /// instance variable, precedes `qual`'s own in the singleton chain.
    fn singleton_ancestor_declares_ivar(&self, qual: &'static str, ivar: &'static str) -> bool {
        let mut seen: HashSet<&'static str> = HashSet::new();
        let mut cur = Some(qual);
        while let Some(k) = cur {
            if !seen.insert(k) {
                break;
            }
            let Some(e) = self.qualified.get(k) else { break };
            if k != qual && e.plain_civar_counts.contains_key(ivar) {
                return true;
            }
            for (w, ctx) in &e.extends_written {
                if let Some(m) = self.resolve_type_name_rbs(w, ctx) {
                    if self.qualified.get(m).is_some_and(|me| me.plain_ivar_counts.contains_key(ivar))
                        || self.instance_ancestor_declares_ivar(m, ivar)
                    {
                        return true;
                    }
                }
            }
            cur = self.superclass_key(k, e);
        }
        false
    }

    /// rigor-rs#1278 / #1375: the instance/singleton definitions whose build
    /// fails on an alias original or an overloading-only method that no
    /// visible surface supplies. Every loaded entry's own aliases and
    /// overloading-only instance methods are checked (bundled core ones too —
    /// a self-type such as `Integer` fails its `define_instance` pre-import),
    /// and a module's implicit `Object` self-type is pre-imported exactly like
    /// an explicit one (Object without BasicObject). Header references resolve
    /// class/module aliases to their targets, never by leaf name. The
    /// reference resolves an alias against the receiver's `definition.methods`
    /// first, then the declaring module's self-types — so a module's own
    /// failure stays, but an includer or extender that already holds the
    /// original builds. Each definition is simulated in `define_instance` /
    /// `build_singleton0` order (superclass, module self-types, earlier
    /// mixins, own members, prepends; `Class` / `Module` for `extend`).
    fn alias_original_failures(
        &self,
        tracking: &DefinitionTracking,
        interface_memo: &mut InterfaceMemo,
    ) -> (HashSet<&'static str>, HashSet<&'static str>) {
        // rigor-rs#1385: a project-declared class/module with an
        // overloading-only instance method is a source of failures even with
        // no project alias and no written self-type: an overload-only method
        // on `Object` (whose original is only in `BasicObject`) fails every
        // module's implicit `Object` self-type pre-import, and the same
        // failure reaches an explicit `: Object` or a module alias include.
        let unresolved_overload_owners: HashSet<&'static str> = tracking
            .invalid_overload_keys
            .iter()
            .map(|&(qual, _, _)| qual)
            .collect();
        let project_overload_entries: Vec<&'static str> = self
            .qualified
            .iter()
            .filter(|(q, e)| {
                !e.overload_only_instance.is_empty()
                    && tracking.decl_first_file.contains_key(*q)
                    && !unresolved_overload_owners.contains(*q)
            })
            .map(|(&q, _)| q)
            .collect();
        if tracking.alias_decls.is_empty() && project_overload_entries.is_empty() {
            // With no project alias, the only reason to run the self-type
            // pre-import simulation is a written self-type whose target
            // carries an alias or overloading-only method (`module A :
            // Integer` / `module A : U`). A self-type cycle of alias-free
            // modules (e.g. stacked include diamonds) has nothing to validate.
            let risky = tracking.selftype_clauses.keys().any(|&qual| {
                self.qualified.get(qual).is_some_and(|entry| {
                    entry.self_types_written.iter().any(|(w, ctx)| {
                        let leaf = w.rsplit("::").next().unwrap_or(w);
                        if leaf.starts_with('_') {
                            return false;
                        }
                        self.resolve_header_ref(w, ctx).is_some_and(|t| {
                            self.qualified.get(t).is_some_and(|te| {
                                !te.aliases.is_empty() || !te.overload_only_instance.is_empty()
                            })
                        })
                    })
                })
            });
            if !risky {
                return (HashSet::new(), HashSet::new());
            }
        }
        // Instance aliases are read directly from each entry's merged
        // `aliases` table (bundled core aliases included — a core self-type
        // such as `Integer` fails on its own core alias); `sing_aliases` stays
        // project-scoped: only project singleton-alias failures are simulated.
        let mut sing_aliases: HashMap<&'static str, Vec<(&'static str, &'static str)>> =
            HashMap::new();
        for &(qual, new, old, singleton) in &tracking.alias_decls {
            if singleton {
                sing_aliases.entry(qual).or_default().push((new, old));
            }
        }

        // Reverse links: who can see an affected definition while building?
        let mut rev_include: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        let mut rev_super: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        let mut rev_selftype: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        let mut rev_extend: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        for (&qual, entry) in &self.qualified {
            for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                if let Some(t) = self.resolve_header_ref(w, ctx) {
                    if self.qualified.get(t).is_some_and(|e| e.is_module) {
                        rev_include.entry(t).or_default().push(qual);
                    }
                }
            }
            if let Some((w, ctx)) = &entry.superclass_written {
                if let Some(t) = self.resolve_header_ref(w, ctx) {
                    if self.qualified.contains_key(t) {
                        rev_super.entry(t).or_default().push(qual);
                    }
                }
            } else if !entry.is_module && qual != "BasicObject" {
                rev_super.entry("Object").or_default().push(qual);
            }
            if entry.is_module {
                if entry.self_types_written.is_empty() {
                    rev_selftype.entry("Object").or_default().push(qual);
                }
                for (w, ctx) in &entry.self_types_written {
                    let leaf = w.rsplit("::").next().unwrap_or(w);
                    if leaf.starts_with('_') {
                        continue;
                    }
                    if let Some(t) = self.resolve_header_ref(w, ctx) {
                        if self.qualified.contains_key(t) {
                            rev_selftype.entry(t).or_default().push(qual);
                        }
                    }
                }
            }
            for (w, ctx) in &entry.extends_written {
                if let Some(t) = self.resolve_header_ref(w, ctx) {
                    if self.qualified.get(t).is_some_and(|e| e.is_module) {
                        rev_extend.entry(t).or_default().push(qual);
                    }
                }
            }
        }

        let mut affected_instance: HashSet<&'static str> = HashSet::new();
        let mut queue: std::collections::VecDeque<&'static str> = tracking
            .alias_decls
            .iter()
            .filter(|&&(_, _, _, singleton)| !singleton)
            .map(|&(qual, _, _, _)| qual)
            .chain(tracking.selftype_clauses.keys().copied())
            .chain(project_overload_entries.iter().copied())
            .collect();
        for &q in &queue {
            affected_instance.insert(q);
        }
        while let Some(k) = queue.pop_front() {
            for map in [&rev_include, &rev_super, &rev_selftype] {
                for &x in map.get(k).into_iter().flatten() {
                    if affected_instance.insert(x) {
                        queue.push_back(x);
                    }
                }
            }
        }

        let all_classes: Vec<&'static str> = self
            .qualified
            .iter()
            .filter(|(_, e)| !e.is_module)
            .map(|(&q, _)| q)
            .collect();
        let all_modules: Vec<&'static str> = self
            .qualified
            .iter()
            .filter(|(_, e)| e.is_module)
            .map(|(&q, _)| q)
            .collect();
        let mut affected_singleton: HashSet<&'static str> = HashSet::new();
        let mut queue: std::collections::VecDeque<&'static str> = sing_aliases
            .keys()
            .copied()
            .chain(affected_instance.iter().copied())
            .collect();
        for &q in &queue {
            affected_singleton.insert(q);
        }
        while let Some(k) = queue.pop_front() {
            for map in [&rev_super, &rev_extend] {
                for &x in map.get(k).into_iter().flatten() {
                    if affected_singleton.insert(x) {
                        queue.push_back(x);
                    }
                }
            }
            if k == "Class" {
                for &x in &all_classes {
                    if affected_singleton.insert(x) {
                        queue.push_back(x);
                    }
                }
            }
            if k == "Module" {
                for &x in all_classes.iter().chain(all_modules.iter()) {
                    if affected_singleton.insert(x) {
                        queue.push_back(x);
                    }
                }
            }
        }

        // Modules whose `define_instance` surface contains an alias or an
        // overloading-only instance method: every other mixin contributes one
        // opaque provider and is not walked.
        let mut define_alias_set: HashSet<&'static str> = self
            .qualified
            .iter()
            .filter(|(_, e)| !e.aliases.is_empty() || !e.overload_only_instance.is_empty())
            .map(|(&q, _)| q)
            .collect();
        let mut define_queue: std::collections::VecDeque<&'static str> =
            define_alias_set.iter().copied().collect();
        while let Some(k) = define_queue.pop_front() {
            for &x in rev_include.get(k).into_iter().flatten() {
                if define_alias_set.insert(x) {
                    define_queue.push_back(x);
                }
            }
        }

        let mut inst_memo: HashMap<&'static str, bool> = HashMap::new();
        let mut sing_memo: HashMap<&'static str, bool> = HashMap::new();
        let mut inst_failed: HashSet<&'static str> = HashSet::new();
        for &q in &affected_instance {
            if self.instance_alias_fails(
                q,
                &affected_instance,
                &define_alias_set,
                &mut inst_memo,
                interface_memo,
            ) {
                inst_failed.insert(q);
            }
        }
        let mut sing_failed: HashSet<&'static str> = HashSet::new();
        for &q in &affected_singleton {
            if self.singleton_alias_fails(
                q,
                &sing_aliases,
                &affected_instance,
                &affected_singleton,
                &define_alias_set,
                &mut inst_memo,
                &mut sing_memo,
                interface_memo,
            ) {
                sing_failed.insert(q);
            }
        }
        // `build_singleton0` builds the instance definition first, so an
        // instance alias failure takes the singleton side with it.
        sing_failed.extend(inst_failed.iter().copied());
        (inst_failed, sing_failed)
    }

    fn instance_alias_fails(
        &self,
        root: &'static str,
        affected: &HashSet<&'static str>,
        define_aliases: &HashSet<&'static str>,
        memo: &mut HashMap<&'static str, bool>,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        let mut stack = HashSet::new();
        self.instance_alias_fails_rec(
            root,
            affected,
            define_aliases,
            memo,
            &mut stack,
            interface_memo,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn instance_alias_fails_rec(
        &self,
        root: &'static str,
        affected: &HashSet<&'static str>,
        define_aliases: &HashSet<&'static str>,
        memo: &mut HashMap<&'static str, bool>,
        stack: &mut HashSet<&'static str>,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        if !affected.contains(root) {
            return false;
        }
        if let Some(&failed) = memo.get(root) {
            return failed;
        }
        if !stack.insert(root) {
            return true;
        }
        let result = (|| {
            let Some(entry) = self.qualified.get(root) else { return true };
            let mut ctx: Vec<AliasProvider> = Vec::new();
            if !entry.is_module {
                if root != "BasicObject" {
                    let sup = match &entry.superclass_written {
                        Some((w, ctx)) => match self.resolve_header_ref(w, ctx) {
                            Some(s) => s,
                            None => return false,
                        },
                        None => match self.qualified.get_key_value("Object") {
                            Some((&object, _)) => object,
                            None => return false,
                        },
                    };
                    if self.qualified.get(sup).is_none_or(|e| e.is_module) {
                        return false;
                    }
                    if self.instance_alias_fails_rec(
                        sup,
                        affected,
                        define_aliases,
                        memo,
                        stack,
                        interface_memo,
                    ) {
                        return true;
                    }
                    ctx.push(AliasProvider::Instance(sup));
                }
            } else if entry.self_types_written.is_empty() {
                match self.qualified.get_key_value("Object") {
                    Some((&object, _)) => {
                        if self.instance_alias_fails_rec(
                            object,
                            affected,
                            define_aliases,
                            memo,
                            stack,
                            interface_memo,
                        ) {
                            return true;
                        }
                    }
                    None => return false,
                }
            } else {
                for (w, ctx) in &entry.self_types_written {
                    let leaf = w.rsplit("::").next().unwrap_or(w);
                    match self.resolve_header_ref(w, ctx) {
                        Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                            if self.flatten_interface_methods(t, interface_memo).is_none() {
                                return false;
                            }
                        }
                        Some(t) if self.qualified.contains_key(t) => {
                            if t == root {
                                return true;
                            }
                            if self.instance_alias_fails_rec(
                                t,
                                affected,
                                define_aliases,
                                memo,
                                stack,
                                interface_memo,
                            ) {
                                return true;
                            }
                        }
                        _ => return false,
                    }
                }
            }
            let mut path = HashSet::new();
            self.define_instance_alias_fails(
                root,
                &mut ctx,
                true,
                affected,
                define_aliases,
                memo,
                interface_memo,
                stack,
                &mut path,
            )
        })();
        stack.remove(root);
        memo.insert(root, result);
        result
    }

    /// Simulate one `define_instance` contribution (rigor-rs#1278 / #1375):
    /// process included modules in declaration order, check this module's own
    /// aliases against its own members + the accumulated receiver surface +
    /// its self-type fallback, check its overloading-only instance methods
    /// against the accumulated surface (never its superclass), then prepended
    /// modules. Returns `true` when an alias original is unresolved or an
    /// overloading-only method has no base.
    #[allow(clippy::too_many_arguments)]
    fn define_instance_alias_fails(
        &self,
        qual: &'static str,
        ctx: &mut Vec<AliasProvider>,
        is_root: bool,
        affected: &HashSet<&'static str>,
        define_aliases: &HashSet<&'static str>,
        inst_memo: &mut HashMap<&'static str, bool>,
        interface_memo: &mut InterfaceMemo,
        stack: &mut HashSet<&'static str>,
        path: &mut HashSet<&'static str>,
    ) -> bool {
        if let Some(entry) = self.qualified.get(qual) {
            if entry.is_module && !interface_memo.self_types_ok.contains(qual) {
                if entry.self_types_written.is_empty() {
                    match self.qualified.get_key_value("Object") {
                        Some((&object, _)) => {
                            if self.instance_alias_fails_rec(
                                object,
                                affected,
                                define_aliases,
                                inst_memo,
                                stack,
                                interface_memo,
                            ) {
                                return true;
                            }
                        }
                        None => return false,
                    }
                } else {
                    for (w, ctx_names) in &entry.self_types_written {
                        let leaf = w.rsplit("::").next().unwrap_or(w);
                        match self.resolve_header_ref(w, ctx_names) {
                            Some(t)
                                if leaf.starts_with('_')
                                    || self.interface_raw.contains_key(t) =>
                            {
                                if self
                                    .flatten_interface_methods(t, interface_memo)
                                    .is_none()
                                {
                                    return false;
                                }
                            }
                            Some(t) if self.qualified.contains_key(t) => {
                                if self.instance_alias_fails_rec(
                                    t,
                                    affected,
                                    define_aliases,
                                    inst_memo,
                                    stack,
                                    interface_memo,
                                ) {
                                    return true;
                                }
                            }
                            _ => return false,
                        }
                    }
                }
                interface_memo.self_types_ok.insert(qual);
            }
        }
        if !affected.contains(qual) && !define_aliases.contains(qual) {
            ctx.push(AliasProvider::DefineInstance(qual));
            return false;
        }
        if !path.insert(qual) {
            return true;
        }
        let Some(entry) = self.qualified.get(qual) else {
            path.remove(qual);
            return false;
        };
        // A module's self-types join its own `definition.methods` before
        // `define_instance` runs; an included/extended module's do not (they
        // are only that module's own alias fallback).
        if is_root && entry.is_module {
            // RBS treats a module with no written self-type as `: Object`:
            // `build_instance` pre-imports it through `define_instance`, which
            // validates Object's (and its included modules') own aliases in
            // THIS definition's context — without Object's BasicObject
            // superclass. Simulate the implicit clause the same way as an
            // explicit one.
            let implicit;
            let self_types: &[(&'static str, Vec<&'static str>)] =
                if entry.self_types_written.is_empty() {
                    let Some((&object, _)) = self.qualified.get_key_value("Object") else {
                        path.remove(qual);
                        return false;
                    };
                    implicit = vec![(object, Vec::new())];
                    &implicit
                } else {
                    &entry.self_types_written
                };
            for (w, ctx_names) in self_types {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx_names) {
                    Some(t)
                        if leaf.starts_with('_')
                            || self.interface_raw.contains_key(t) =>
                    {
                        ctx.push(AliasProvider::Interface(t));
                    }
                    Some(t) if self.qualified.contains_key(t) => {
                        // RBS's `build_instance` pre-imports each
                        // class/module self-type through `define_instance`
                        // into THIS definition before running the module's
                        // own `define_instance`. Simulate that contribution
                        // in the current receiver context: the self-type's
                        // own superclass is not merged, so an alias it (or
                        // an included module) declares cannot resolve
                        // through `Object` here even though the self-type
                        // builds on its own.
                        let empty_ctx = ctx.is_empty();
                        let failed = if empty_ctx {
                            if let Some(&failed) = interface_memo.preimport_empty.get(t) {
                                failed
                            } else {
                                let mut tmp_ctx = Vec::new();
                                let mut tmp_path = HashSet::new();
                                let failed = self.define_instance_alias_fails(
                                    t,
                                    &mut tmp_ctx,
                                    false,
                                                affected,
                                    define_aliases,
                                    inst_memo,
                                    interface_memo,
                                    stack,
                                    &mut tmp_path,
                                );
                                interface_memo.preimport_empty.insert(t, failed);
                                failed
                            }
                        } else {
                            self.define_instance_alias_fails(
                                t,
                                ctx,
                                false,
                                        affected,
                                define_aliases,
                                inst_memo,
                                interface_memo,
                                stack,
                                path,
                            )
                        };
                        if failed {
                            path.remove(qual);
                            return true;
                        }
                        if empty_ctx {
                            // Same surface as the walked contribution, without
                            // re-walking it per receiver root.
                            ctx.push(AliasProvider::DefineInstance(t));
                        }
                    }
                    _ => {
                        path.remove(qual);
                        return false;
                    }
                }
            }
        }
        let mut own_interfaces: Vec<&'static str> = Vec::new();
        for (w, ctx_names) in &entry.includes_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            match self.resolve_header_ref(w, ctx_names) {
                Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                    if self.define_instance_alias_fails(
                        t,
                        ctx,
                        false,
                        affected,
                        define_aliases,
                        inst_memo,
                        interface_memo,
                        stack,
                        path,
                    ) {
                        path.remove(qual);
                        return true;
                    }
                }
                Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                    own_interfaces.push(t);
                }
                _ => {
                    path.remove(qual);
                    return false;
                }
            }
        }
        for (&new_name, &old) in &entry.aliases {
            let own = self.own_instance_member_contains(qual, old, Some(new_name));
            let via_interface = !own
                && own_interfaces
                    .iter()
                    .any(|&t| self.interface_surface_contains(t, old, interface_memo));
            let via_self = !own
                && !via_interface
                && self.module_self_type_fallback_contains(qual, old, interface_memo);
            let via_ctx = !own
                && !via_interface
                && !via_self
                && self.alias_ctx_contains(ctx, old, interface_memo);
            if !own && !via_interface && !via_ctx && !via_self {
                path.remove(qual);
                return true;
            }
        }
        for &name in &entry.overload_only_instance {
            // `define_method`'s overloading-only arm raises
            // `InvalidOverloadMethodError` unless the base method is already
            // in this definition or this import's `new_methods` (never the
            // declaring class's superclass).
            if !self.alias_ctx_contains(ctx, name, interface_memo) {
                path.remove(qual);
                return true;
            }
        }
        ctx.push(AliasProvider::Own(qual));
        for t in own_interfaces {
            ctx.push(AliasProvider::Interface(t));
        }
        for (w, ctx_names) in &entry.prepends_written {
            match self.resolve_header_ref(w, ctx_names) {
                Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                    if self.define_instance_alias_fails(
                        t,
                        ctx,
                        false,
                        affected,
                        define_aliases,
                        inst_memo,
                        interface_memo,
                        stack,
                        path,
                    ) {
                        path.remove(qual);
                        return true;
                    }
                }
                _ => {
                    path.remove(qual);
                    return false;
                }
            }
        }
        path.remove(qual);
        false
    }

    fn module_self_type_fallback_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        let Some(entry) = self.qualified.get(qual) else { return true };
        if !entry.is_module {
            return false;
        }
        if entry.self_types_written.is_empty() {
            return match self.qualified.get_key_value("Object") {
                Some((&object, _)) => self.build_instance_methods_contains(
                    object,
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ),
                None => true,
            };
        }
        for (w, ctx) in &entry.self_types_written {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            match self.resolve_header_ref(w, ctx) {
                Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                    if self.interface_surface_contains(t, old, interface_memo) {
                        return true;
                    }
                }
                Some(t) if self.qualified.contains_key(t) => {
                    if self.build_instance_methods_contains(
                        t,
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    ) {
                        return true;
                    }
                }
                _ => return true,
            }
        }
        false
    }

    fn interface_surface_contains(
        &self,
        key: &'static str,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        match self.flatten_interface_methods(key, interface_memo) {
            Some(surface) => surface.contains(old),
            None => true,
        }
    }

    fn alias_ctx_contains(
        &self,
        ctx: &[AliasProvider],
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        for &provider in ctx.iter().rev() {
            let found = match provider {
                AliasProvider::Own(qual) => self.own_instance_member_contains(qual, old, None),
                AliasProvider::Instance(qual) => self.build_instance_methods_contains(
                    qual,
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ),
                AliasProvider::DefineInstance(qual) => self.define_instance_surface_contains(
                    qual,
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ),
                AliasProvider::Interface(key) => {
                    self.interface_surface_contains(key, old, interface_memo)
                }
                AliasProvider::Singleton(qual) => self.singleton_definition_surface_contains(
                    qual,
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ),
            };
            if found {
                return true;
            }
        }
        false
    }

    fn own_instance_member_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        alias_new: Option<&'static str>,
    ) -> bool {
        let Some(entry) = self.qualified.get(qual) else { return true };
        if entry.methods.contains_key(old) || entry.attr_methods.contains(old) {
            return true;
        }
        if entry.aliases.contains_key(old) {
            if let Some(new_name) = alias_new {
                if old == new_name && entry.aliases.get(old).copied() == Some(old) {
                    return false;
                }
            }
            return true;
        }
        false
    }

    fn own_singleton_member_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        alias_new: Option<&'static str>,
    ) -> bool {
        let Some(entry) = self.qualified.get(qual) else { return true };
        if entry.singleton_methods.contains_key(old) || entry.singleton_attr_methods.contains(old) {
            return true;
        }
        if entry.singleton_aliases.contains_key(old) {
            if let Some(new_name) = alias_new {
                if old == new_name
                    && entry.singleton_aliases.get(old).copied() == Some(old)
                {
                    return false;
                }
            }
            return true;
        }
        false
    }

    /// Whether `old` is in a full `build_instance` method surface: own
    /// members, the superclass chain (for a class), module self-type
    /// contributions (interface methods or a `define_instance` surface),
    /// includes and prepends.
    fn build_instance_methods_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
        seen: &mut HashSet<&'static str>,
    ) -> bool {
        if !seen.insert(qual) {
            return false;
        }
        let result = (|| {
            let Some(entry) = self.qualified.get(qual) else { return true };
            if self.own_instance_member_contains(qual, old, None) {
                return true;
            }
            if !entry.is_module {
                if qual != "BasicObject" {
                    let sup = match &entry.superclass_written {
                        Some((w, ctx)) => match self.resolve_header_ref(w, ctx) {
                            Some(s) => s,
                            None => return true,
                        },
                        None => match self.qualified.get_key_value("Object") {
                            Some((&object, _)) => object,
                            None => return true,
                        },
                    };
                    if self.qualified.get(sup).is_none_or(|e| e.is_module) {
                        return true;
                    }
                    if self.build_instance_methods_contains(sup, old, interface_memo, seen) {
                        return true;
                    }
                }
            } else if entry.self_types_written.is_empty() {
                // RBS pre-imports the implicit `Object` self-type through
                // `define_instance` — Object's own members and includes, NOT
                // Object's BasicObject superclass.
                match self.qualified.get_key_value("Object") {
                    Some((&object, _)) => {
                        if self.define_instance_surface_contains(
                            object,
                            old,
                            interface_memo,
                            seen,
                        ) {
                            return true;
                        }
                    }
                    None => return true,
                }
            } else {
                for (w, ctx) in &entry.self_types_written {
                    let leaf = w.rsplit("::").next().unwrap_or(w);
                    match self.resolve_header_ref(w, ctx) {
                        Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                            if self.interface_surface_contains(t, old, interface_memo) {
                                return true;
                            }
                        }
                        Some(t) if self.qualified.contains_key(t) => {
                            if self.define_instance_surface_contains(
                                t,
                                old,
                                interface_memo,
                                seen,
                            ) {
                                return true;
                            }
                        }
                        _ => return true,
                    }
                }
            }
            for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx) {
                    Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                        if self.define_instance_surface_contains(t, old, interface_memo, seen) {
                            return true;
                        }
                    }
                    Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                        if self.interface_surface_contains(t, old, interface_memo) {
                            return true;
                        }
                    }
                    _ => return true,
                }
            }
            false
        })();
        seen.remove(qual);
        result
    }

    /// Whether `old` is in one `define_instance` contribution: own members
    /// plus included/prepended modules recursively — no superclass and no
    /// self-types.
    fn define_instance_surface_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
        seen: &mut HashSet<&'static str>,
    ) -> bool {
        if !seen.insert(qual) {
            return false;
        }
        let result = (|| {
            let Some(entry) = self.qualified.get(qual) else { return true };
            if self.own_instance_member_contains(qual, old, None) {
                return true;
            }
            for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx) {
                    Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                        if self.define_instance_surface_contains(t, old, interface_memo, seen) {
                            return true;
                        }
                    }
                    Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                        if self.interface_surface_contains(t, old, interface_memo) {
                            return true;
                        }
                    }
                    _ => return true,
                }
            }
            false
        })();
        seen.remove(qual);
        result
    }

    /// Whether `old` is in a full `build_singleton0` surface: own singleton
    /// members, the singleton superclass chain (ending at `Class` / `Module`
    /// instance methods), and extended modules / interfaces.
    fn singleton_definition_surface_contains(
        &self,
        qual: &'static str,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
        seen: &mut HashSet<&'static str>,
    ) -> bool {
        if !seen.insert(qual) {
            return false;
        }
        let result = (|| {
            let Some(entry) = self.qualified.get(qual) else { return true };
            if self.own_singleton_member_contains(qual, old, None) {
                return true;
            }
            if !entry.is_module {
                if qual == "BasicObject" {
                    if self.build_instance_methods_contains(
                        "Class",
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    ) {
                        return true;
                    }
                } else {
                    let sup = match &entry.superclass_written {
                        Some((w, ctx)) => match self.resolve_header_ref(w, ctx) {
                            Some(s) => s,
                            None => return true,
                        },
                        None => match self.qualified.get_key_value("Object") {
                            Some((&object, _)) => object,
                            None => return true,
                        },
                    };
                    if self.qualified.get(sup).is_none_or(|e| e.is_module) {
                        return true;
                    }
                    if self.singleton_definition_surface_contains(sup, old, interface_memo, seen) {
                        return true;
                    }
                }
            } else if self.build_instance_methods_contains(
                "Module",
                old,
                interface_memo,
                &mut HashSet::new(),
            ) {
                return true;
            }
            for (w, ctx) in &entry.extends_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx) {
                    Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                        if self.define_instance_surface_contains(t, old, interface_memo, seen) {
                            return true;
                        }
                    }
                    Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                        if self.interface_surface_contains(t, old, interface_memo) {
                            return true;
                        }
                    }
                    _ => return true,
                }
            }
            false
        })();
        seen.remove(qual);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn singleton_alias_fails(
        &self,
        root: &'static str,
        sing_aliases: &HashMap<&'static str, Vec<(&'static str, &'static str)>>,
        affected_instance: &HashSet<&'static str>,
        affected_singleton: &HashSet<&'static str>,
        define_aliases: &HashSet<&'static str>,
        inst_memo: &mut HashMap<&'static str, bool>,
        sing_memo: &mut HashMap<&'static str, bool>,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        let mut stack = HashSet::new();
        self.singleton_alias_fails_rec(
            root,
            sing_aliases,
            affected_instance,
            affected_singleton,
            define_aliases,
            inst_memo,
            sing_memo,
            &mut stack,
            interface_memo,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn singleton_alias_fails_rec(
        &self,
        root: &'static str,
        sing_aliases: &HashMap<&'static str, Vec<(&'static str, &'static str)>>,
        affected_instance: &HashSet<&'static str>,
        affected_singleton: &HashSet<&'static str>,
        define_aliases: &HashSet<&'static str>,
        inst_memo: &mut HashMap<&'static str, bool>,
        sing_memo: &mut HashMap<&'static str, bool>,
        stack: &mut HashSet<&'static str>,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        if !affected_singleton.contains(root) {
            return false;
        }
        if let Some(&failed) = sing_memo.get(root) {
            return failed;
        }
        if !stack.insert(root) {
            return true;
        }
        let result = (|| {
            if self.instance_alias_fails_rec(
                root,
                affected_instance,
                define_aliases,
                inst_memo,
                &mut HashSet::new(),
                interface_memo,
            ) {
                return true;
            }
            let Some(entry) = self.qualified.get(root) else { return false };
            let mut ctx: Vec<AliasProvider> = Vec::new();
            if !entry.is_module {
                if root == "BasicObject" {
                    if self.instance_alias_fails_rec(
                        "Class",
                                affected_instance,
                        define_aliases,
                        inst_memo,
                        stack,
                        interface_memo,
                    ) {
                        return true;
                    }
                    ctx.push(AliasProvider::Instance("Class"));
                } else {
                    let sup = match &entry.superclass_written {
                        Some((w, ctx_names)) => match self.resolve_header_ref(w, ctx_names) {
                            Some(s) => s,
                            None => return false,
                        },
                        None => match self.qualified.get_key_value("Object") {
                            Some((&object, _)) => object,
                            None => return false,
                        },
                    };
                    if self.qualified.get(sup).is_none_or(|e| e.is_module) {
                        return false;
                    }
                    if self.singleton_alias_fails_rec(
                        sup,
                                sing_aliases,
                        affected_instance,
                        affected_singleton,
                        define_aliases,
                        inst_memo,
                        sing_memo,
                        stack,
                        interface_memo,
                    ) {
                        return true;
                    }
                    ctx.push(AliasProvider::Singleton(sup));
                }
            } else {
                if !self.qualified.contains_key("Module") {
                    return false;
                }
                if self.instance_alias_fails_rec(
                    "Module",
                        affected_instance,
                    define_aliases,
                    inst_memo,
                    stack,
                    interface_memo,
                ) {
                    return true;
                }
                ctx.push(AliasProvider::Instance("Module"));
            }
            let mut extended_interfaces: Vec<&'static str> = Vec::new();
            let mut path = HashSet::new();
            for (w, ctx_names) in &entry.extends_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                match self.resolve_header_ref(w, ctx_names) {
                    Some(t) if self.qualified.get(t).is_some_and(|e| e.is_module) => {
                        if self.define_instance_alias_fails(
                            t,
                            &mut ctx,
                            false,
                                        affected_instance,
                            define_aliases,
                            inst_memo,
                            interface_memo,
                            stack,
                            &mut path,
                        ) {
                            return true;
                        }
                    }
                    Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                        if self.flatten_interface_methods(t, interface_memo).is_none() {
                            return false;
                        }
                        extended_interfaces.push(t);
                    }
                    _ => return false,
                }
            }
            for t in extended_interfaces {
                ctx.push(AliasProvider::Interface(t));
            }
            if let Some(list) = sing_aliases.get(root) {
                for &(new_name, old) in list {
                    let own = self.own_singleton_member_contains(root, old, Some(new_name));
                    let via_ctx =
                        !own && self.alias_ctx_contains(&ctx, old, interface_memo);
                    if !own && !via_ctx {
                        return true;
                    }
                }
            }
            false
        })();
        stack.remove(root);
        sing_memo.insert(root, result);
        result
    }

    /// The nearest instance-side original of `name` among `qual`'s
    /// ancestors (`qual` itself included when `include_self`).
    fn inherited_instance_slot(&self, qual: &'static str, name: &'static str, include_self: bool) -> Option<MethodSlot> {
        let mut seen = HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        if include_self {
            queue.push_back(qual);
        } else {
            seen.insert(qual);
            queue.extend(self.health_links(qual).into_iter().flatten());
            // A module's own overloading-only member continues its self-type
            // definition too (`module M : K` / implicit Object), which
            // `build_instance` imports before `define_instance`.
            if let Some(e) = self.qualified.get(qual) {
                if e.is_module {
                    if e.self_types_written.is_empty() {
                        if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                            queue.push_back(object);
                        }
                    } else {
                        for (w, ctx) in &e.self_types_written {
                            let leaf = w.rsplit("::").next().unwrap_or(w);
                            if leaf.starts_with('_') {
                                continue;
                            }
                            if let Some(target) = self.resolve_type_name_rbs(w, ctx) {
                                if self.qualified.contains_key(target) {
                                    queue.push_back(target);
                                }
                            }
                        }
                    }
                }
            }
        }
        while let Some(k) = queue.pop_front() {
            if !seen.insert(k) {
                continue;
            }
            if let Some(e) = self.qualified.get(k) {
                if !e.overload_pending.contains_key(&(name, false)) {
                    if let Some(&v) = e.methods.get(name) {
                        return Some(v);
                    }
                    if e.attr_methods.contains(name) || e.aliases.contains_key(name) {
                        return Some((None, None, false));
                    }
                }
                // A module's implicit/explicit self-types are imported by
                // `build_instance` BEFORE `define_instance` imports its
                // includes and own members, so an overloading-only member can
                // continue a self-type original (`module M : K`).
                if e.is_module {
                    if e.self_types_written.is_empty() {
                        if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                            queue.push_back(object);
                        }
                    } else {
                        for (w, ctx) in &e.self_types_written {
                            let leaf = w.rsplit("::").next().unwrap_or(w);
                            if leaf.starts_with('_') {
                                continue;
                            }
                            if let Some(target) = self.resolve_type_name_rbs(w, ctx) {
                                if self.qualified.contains_key(target) {
                                    queue.push_back(target);
                                }
                            }
                        }
                    }
                }
            }
            queue.extend(self.health_links(k).into_iter().flatten());
        }
        None
    }

    /// The singleton-side twin of [`Self::inherited_instance_slot`].
    fn inherited_singleton_slot(&self, qual: &'static str, name: &'static str) -> Option<MethodSlot> {
        if name == "new" {
            // Derived from `initialize`: the instance return, any arity.
            let own = self.qualified.get(qual).and_then(|e| e.singleton_methods.get(name)).copied();
            let leaf = qual.rsplit("::").next().unwrap_or(qual);
            return Some(match own {
                Some((Some(r), _, f)) if r == qual || r == leaf => (Some(r), None, f),
                _ => (None, None, false),
            });
        }
        // RBS `build_singleton0` imports the superclass singleton definition
        // first, then each class's `extend`ed modules (written order, later
        // wins), then the class's own singleton members. Walk the superclass
        // chain rootmost -> qual so later entries override earlier ones; the
        // pending key on `qual` itself is skipped (it is the declaration being
        // resolved).
        let mut chain: Vec<&'static str> = Vec::new();
        let mut seen_chain = HashSet::new();
        let mut cur = Some(qual);
        while let Some(k) = cur {
            if !seen_chain.insert(k) {
                break;
            }
            let Some(e) = self.qualified.get(k) else { break };
            chain.push(k);
            if e.is_module {
                break;
            }
            cur = self.superclass_key(k, e);
        }
        let mut slot: Option<MethodSlot> = None;
        for &k in chain.iter().rev() {
            let Some(e) = self.qualified.get(k) else { continue };
            for (w, ctx) in &e.extends_written {
                if let Some(m) = self.resolve_type_name_rbs(w, ctx) {
                    if self.qualified.get(m).is_some_and(|me| me.is_module) {
                        if let Some(v) = self.inherited_instance_slot(m, name, true) {
                            slot = Some(v);
                        }
                    }
                }
            }
            if !e.overload_pending.contains_key(&(name, true)) {
                if let Some(&v) = e.singleton_methods.get(name) {
                    slot = Some(v);
                } else if e.singleton_attr_methods.contains(name)
                    || e.singleton_aliases.contains_key(name)
                {
                    slot = Some((None, None, false));
                }
            }
        }
        if slot.is_some() {
            return slot;
        }
        let is_module = self.qualified.get(qual).is_some_and(|e| e.is_module);
        let meta = if is_module { "Module" } else { "Class" };
        self.qualified
            .get_key_value(meta)
            .and_then(|(&m, _)| self.inherited_instance_slot(m, name, true))
    }

    /// Resolve a class/module/interface HEADER reference (`<`, `include`,
    /// `prepend`, `extend`, module self-type) as RBS's `resolve_type_names`
    /// leaves it: lexical scopes innermost→root, chasing class/module aliases
    /// to their canonical target (`class U2 = U` ⇒ `U`). Never resolves an
    /// alias by its leaf name; a failed alias normalization returns `None`.
    #[inline]
    fn resolve_header_ref(&self, written: &str, ctx: &[&'static str]) -> Option<&'static str> {
        // Fast path: with no class/module aliases loaded, the lexical walk
        // cannot chase an alias and the cheaper lookup is equivalent.
        if self.class_alias_targets.is_empty() {
            return self.resolve_type_name_rbs(written, ctx);
        }
        resolve_lexical_name(written, ctx, self)
    }

    /// `key`'s resolved superclass (implicit `Object` for a class).
    fn superclass_key(&self, key: &'static str, entry: &ClassEntry) -> Option<&'static str> {
        if entry.is_module || key == "BasicObject" {
            return None;
        }
        match &entry.superclass_written {
            Some((w, ctx)) => self.resolve_header_ref(w, ctx),
            None => self.qualified.get_key_value("Object").map(|(&k, _)| k),
        }
    }

    fn health_links(&self, key: &'static str) -> Vec<Option<&'static str>> {
        let Some(entry) = self.qualified.get(key) else {
            return Vec::new();
        };
        let mut links: Vec<Option<&'static str>> = Vec::new();
        for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
            links.push(self.resolve_header_ref(w, ctx));
        }
        match &entry.superclass_written {
            Some((w, ctx)) => links.push(self.resolve_header_ref(w, ctx)),
            None if !entry.is_module && key != "BasicObject" => {
                links.push(self.qualified.get_key_value("Object").map(|(&k, _)| k));
            }
            None => {}
        }
        links
    }

    /// The links `health_failed` closes over: the instance ancestor links
    /// (`superclass` / `include` / `prepend`) plus a module's class-like
    /// self-types — or its implicit `Object` self-type when none is written —
    /// which `RBS::DefinitionBuilder::AncestorBuilder#instance_ancestors`
    /// recurses into (`mod.name.class?`; interfaces are skipped). A missing
    /// self-type answers `None`, which reads as a failed build.
    fn health_failure_links(&self, key: &'static str) -> Vec<Option<&'static str>> {
        let mut links = self.health_links(key);
        let Some(entry) = self.qualified.get(key) else {
            return links;
        };
        if !entry.is_module {
            return links;
        }
        if entry.self_types_written.is_empty() {
            links.push(self.qualified.get_key_value("Object").map(|(&k, _)| k));
        } else {
            for (w, ctx) in &entry.self_types_written {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                if leaf.starts_with('_') {
                    continue;
                }
                links.push(self.resolve_header_ref(w, ctx));
            }
        }
        links
    }

    fn health_failed(
        &self,
        key: &'static str,
        direct: &HashSet<&'static str>,
        memo: &mut HashMap<&'static str, bool>,
        stack: &mut HashSet<&'static str>,
    ) -> bool {
        if let Some(&f) = memo.get(key) {
            return f;
        }
        if !stack.insert(key) {
            return true;
        }
        let failed = direct.contains(key) || {
            self.health_failure_links(key).into_iter().any(|l| match l {
                Some(t) if self.qualified.contains_key(t) => {
                    self.health_failed(t, direct, memo, stack)
                }
                _ => true,
            })
        };
        stack.remove(key);
        memo.insert(key, failed);
        failed
    }

    /// rigor-rs#1336: close SINGLETON-side build failures over the links that
    /// inherit them. A direct singleton failure (`extend` of a missing or
    /// non-module target, an unknown singleton alias, a duplicated
    /// `self.@ivar`) is inherited down the class superclass chain, and a
    /// class/module whose `extend M` resolves to a module whose INSTANCE
    /// definition fails also fails its own singleton build. Instance-side
    /// failures already reach this set through `health_failed` (an instance
    /// failure takes the singleton side with it).
    fn propagate_singleton_build_failures(
        &self,
        dup_unbuildable: &mut HashSet<(&'static str, bool)>,
        instance_failed: &HashSet<&'static str>,
    ) {
        let mut singleton_failed: HashSet<&'static str> = dup_unbuildable
            .iter()
            .filter(|&&(_, single)| single)
            .map(|&(q, _)| q)
            .collect();
        singleton_failed.extend(instance_failed.iter().copied());
        for (&qual, entry) in &self.qualified {
            for (w, ctx) in &entry.extends_written {
                let Some(target) = resolve_lexical_name(w, ctx, self) else {
                    continue;
                };
                if self.qualified.get(target).is_some_and(|e| e.is_module)
                    && instance_failed.contains(target)
                {
                    singleton_failed.insert(qual);
                }
            }
        }
        loop {
            let mut grew = false;
            for (&qual, entry) in &self.qualified {
                if entry.is_module || singleton_failed.contains(qual) {
                    continue;
                }
                let superclass = match &entry.superclass_written {
                    Some((w, ctx)) => resolve_lexical_name(w, ctx, self),
                    None if qual != "BasicObject" => {
                        self.qualified.get_key_value("Object").map(|(&k, _)| k)
                    }
                    None => None,
                };
                if let Some(sup) = superclass {
                    if self.qualified.get(sup).is_some_and(|e| !e.is_module)
                        && singleton_failed.contains(sup)
                    {
                        singleton_failed.insert(qual);
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }
        for qual in singleton_failed {
            dup_unbuildable.insert((qual, true));
        }
    }

    /// Parse one RBS source and fold its top-level class/module declarations in.
    /// Fold one ALREADY-PARSED signature's top-level declarations in. `ctx` is
    /// the per-file resolution context a PROJECT signature ingests under
    /// (issue #168 — `use` imports and `# resolve-type-names: false`); `None`
    /// is the bundled/plugin path, byte-identical to the previous behaviour.
    fn ingest_sig(&mut self, code: &'static str, sig: &SignatureNode<'_>, ctx: Option<&FileSigCtx>) {
        self.conformance.walk(code, sig.directives(), sig.declarations());
        for decl in sig.declarations().iter() {
            // `false` = top-level (file-level) declaration: only these may enter
            // the `toplevel_classes` set. `code` is threaded so the ATM substrate
            // can slice verbatim written forms for `RetainedParamType::Other`.
            match decl {
                Node::Class(c) => self.ingest_class(&c, false, &[], code, ctx),
                Node::Module(m) => self.ingest_module(&m, false, &[], code, ctx),
                // Collection-shape stage 2b: a TOP-LEVEL `ENV: …` object
                // constant. The nested dispatch (`collect_members`) deliberately
                // does NOT mirror this — see `CoreData::object_constants`.
                Node::Constant(c) => {
                    self.ingest_object_constant(&c, ctx);
                    // rigor-rs#878: the `rbs_loader.constant_type` table, which
                    // DOES take every constant decl — qualified top-level names
                    // (`Float::DIG:`) included.
                    self.ingest_constant_decl(&c, &[], ctx);
                }
                Node::TypeAlias(ta) => self.ingest_type_alias(&ta, code, &[], ctx),
                Node::Interface(i) => self.ingest_interface(&i, &[], code, ctx),
                Node::ClassAlias(ca) => self.record_class_alias(
                    &ca.new_name(),
                    &ca.old_name(),
                    &[],
                ),
                Node::ModuleAlias(ma) => self.record_class_alias(
                    &ma.new_name(),
                    &ma.old_name(),
                    &[],
                ),
                Node::Global(g) => {
                    self.global_names.insert(intern(g.name().as_str()));
                }
                _ => {}
            }
        }
    }

    /// Collection-shape stage 2b: record a TOP-LEVEL RBS object-constant
    /// declaration (`ENV: RBS::Unnamed::ENVClass`) as `name -> declared class`.
    ///
    /// Only a bare `ClassInstanceType` right-hand side is recorded — a generic
    /// application keeps just its constructor name (`ARGV: Array[String]` ⇒
    /// `Array`, which is exactly the erasure every other return slot performs).
    /// A literal / optional / union / interface type (`CROSS_COMPILING: true?`)
    /// is skipped, so the map only ever carries a name the class tables can
    /// resolve. First write wins.
    fn ingest_object_constant(&mut self, c: &ruby_rbs::node::ConstantNode, ctx: Option<&FileSigCtx>) {
        let Some(name) = type_name_str(&c.name()) else {
            return;
        };
        // A namespaced declaration name (`Foo::BAR: ...` written at file level)
        // is not a bare constant read at a use site; skip it rather than key the
        // map on a name the typer's `ConstantRead` arm cannot produce.
        if name.contains("::") {
            return;
        }
        let Node::ClassInstanceType(ci) = c.type_() else {
            return;
        };
        let Some(class) = member_name(ctx, &ci.name()) else {
            return;
        };
        // The value feeds `method_return`-family lookups, which key on registry
        // names with no `::` root marker.
        let class = class.strip_prefix("::").unwrap_or(class);
        self.object_constants.entry(name).or_insert(class);
    }

    /// rigor-rs#878 — record one RBS constant declaration (`ARGV:` at top
    /// level, `Float::DIG:` qualified at top level, `K: T` as a class/module
    /// member) into [`CoreData::constant_types`], keyed by its qualified
    /// decl name (the [`qualified_name`] convention: `enclosing`'s innermost
    /// path + the decl's own namespace path + leaf, `::`-rooted names
    /// unrooted). First write wins, the project-wide discipline.
    fn ingest_constant_decl(
        &mut self,
        c: &ruby_rbs::node::ConstantNode,
        enclosing: &[&'static str],
        ctx: Option<&FileSigCtx>,
    ) {
        let name = qualified_name(enclosing, &c.name());
        let shape = retained_const_type(&c.type_(), ctx, enclosing, self);
        self.constant_types.entry(name).or_insert(shape);
    }

    /// rigor-rs#811: record a `class X = Y` / `module X = Y` declaration as
    /// `new → (old written, decl ctx)` in `class_alias_targets`, the
    /// `TypeNameResolver` `aliases` table [`resolve_lexical_name`] chases
    /// (`Mutex` ⇒ `Thread::Mutex`, so an `expected:` label renders the
    /// resolved target the oracle prints). First write wins. The new name
    /// deliberately does NOT join `known_type_names`: that set mirrors the
    /// resolver's `all_names` (class/interface/`type` decls only — an alias
    /// is NOT a `has_type_name?` hit), and the consumers that mirror
    /// `env.type_name?` / `UseMap::Table#known_types` (which DO merge
    /// `class_alias_decls`) union `class_alias_targets` at their call sites.
    fn record_class_alias(
        &mut self,
        new_name: &ruby_rbs::node::TypeNameNode,
        old_name: &ruby_rbs::node::TypeNameNode,
        enclosing: &[&'static str],
    ) {
        let qual = qualified_name(enclosing, new_name);
        if let Some(old) = written_ref(old_name) {
            self.class_alias_targets
                .entry(qual)
                .or_insert_with(|| (old, enclosing.to_vec()));
        }
    }

    /// Fold one `type X = ...` alias into the global map (ATM substrate). First
    /// write wins on reopen. The RHS is retained one level deep (aliases inside
    /// are kept as `Alias(..)` leaves, not expanded — Slice 2 owns expansion).
    fn ingest_type_alias(
        &mut self,
        ta: &TypeAliasNode,
        code: &str,
        enclosing: &[&'static str],
        ctx: Option<&FileSigCtx>,
    ) {
        if type_name_str(&ta.name()).is_none() {
            return;
        }
        self.known_type_names.insert(qualified_name(enclosing, &ta.name()));
        // The alias's declared type params (`type range[T] = Range[T] | _Range[T]`)
        // are retained so a USE site `range[int]` can substitute positionally —
        // the reference `expand_alias2(name, args)` semantics — when a label
        // renders the expansion.
        let params: Vec<&'static str> = ta
            .type_params()
            .iter()
            .filter_map(|tp| match tp {
                Node::TypeParam(p) => {
                    let name = p.name();
                    (!name.as_str().is_empty()).then(|| intern(name.as_str()))
                }
                _ => None,
            })
            .collect();
        let rhs = retained_param_type(&ta.type_(), code, ctx, enclosing, self);
        // rigor-rs#811/#1381: key ONLY by the QUALIFIED decl name. A use site
        // retains its lexically resolved name (`App::foo`), so exact lookup is
        // enough; a namespaced alias must NOT acquire a leaf fallback the
        // reference's `env.type_alias_decls` would never resolve outside its
        // namespace.
        let qual = qualified_name(enclosing, &ta.name());
        self.type_alias_defs.entry(qual).or_insert(rhs);
        self.type_alias_params.entry(qual).or_insert(params);
    }

    /// Fold one `interface _X ... end` into the global raw map (ATM
    /// substrate), recording its declared instance-method names in declaration
    /// order, its `include` members, and its instance aliases (rigor-rs#1252).
    /// First write wins on reopen.
    fn ingest_interface(
        &mut self,
        i: &InterfaceNode,
        enclosing: &[&'static str],
        code: &'static str,
        ctx: Option<&FileSigCtx>,
    ) {
        let Some(name) = type_name_str(&i.name()) else {
            return;
        };
        let qual = qualified_name(enclosing, &i.name());
        if self.conformance.current_is_project() {
            self.interface_project_declared.insert(qual);
        } else {
            self.interface_non_project_declared.insert(qual);
        }
        let child_enclosing: Vec<&'static str> =
            enclosing.iter().copied().chain(std::iter::once(qual)).collect();
        self.known_type_names.insert(qual);
        let mut raw = RawInterface {
            decl_type_params: i.type_params().iter().count(),
            type_param_required: required_type_params(i.type_params()),
            ..Default::default()
        };
        raw.members.member_ctxs.push(child_enclosing.clone());
        raw.members.project = ctx.is_some();
        for member in i.members().iter() {
            match member {
                Node::MethodDefinition(md) => {
                    let mname = intern(md.name().as_str());
                    if !raw.own_methods.contains(&mname) {
                        raw.own_methods.push(mname);
                    }
                    let (ret, arity, nilable, ret_instance, ret_self, ret_void, ret_bot) =
                        method_signature(&md, ctx);
                    let instance_ret = if ret.is_none() && (ret_instance || ret_self) {
                        Some(SELF_RETURN)
                    } else {
                        ret
                    };
                    if ret_void && !raw.members.methods.contains_key(mname) {
                        raw.members.void_methods.insert(mname);
                    }
                    if ret_bot && !raw.members.methods.contains_key(mname) {
                        raw.members.bot_methods.insert(mname);
                    }
                    raw.members
                        .methods
                        .entry(mname)
                        .or_insert((instance_ret, arity, nilable));
                    // The per-overload / tuple / block signatures are only
                    // consumed for project-signature interfaces (the module
                    // self-type alias case); skipping them for the bundled
                    // core/stdlib set keeps the embedded load cheap.
                    if ctx.is_some() {
                        if let Some(shapes) = tuple_return(&md, ctx) {
                            raw.members.tuple_returns.entry(mname).or_insert(shapes);
                        }
                        if let Some(br) = block_overload_return(&md, ctx) {
                            raw.members.block_returns.entry(mname).or_insert(br);
                        }
                        if let Some(bfr) = block_free_overload_return(&md, ctx) {
                            raw.members.block_free_returns.entry(mname).or_insert(bfr);
                        }
                        raw.members.method_overloads.entry(mname).or_insert_with(|| {
                            method_overloads(&md, code, ctx, &child_enclosing, self)
                        });
                    }
                }
                Node::Include(inc) => {
                    if let Some(w) = written_ref_ctx(ctx, &inc.name()) {
                        let pair = (w, enclosing.to_vec());
                        if !raw.includes.contains(&pair) {
                            raw.includes.push(pair);
                        }
                    }
                }
                Node::Alias(a) => {
                    if a.kind() == AliasKind::Instance {
                        let new_name = intern(a.new_name().as_str());
                        let old_name = intern(a.old_name().as_str());
                        if !raw.aliases.contains(&(new_name, old_name)) {
                            raw.aliases.push((new_name, old_name));
                        }
                        if let Some(file) = self.current_definition_file() {
                            if !raw
                                .alias_files
                                .iter()
                                .any(|&(n, o, f)| n == new_name && o == old_name && f == file)
                            {
                                raw.alias_files.push((new_name, old_name, file));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // rigor-rs#811: qualified + leaf keys (see [`Self::ingest_type_alias`])
        // — a retained `Hash::_Pair` hits the qualified key, an unresolved
        // `_Pair` keeps finding the leaf entry.
        self.interface_raw.entry(qual).or_insert_with(|| raw.clone());
        if qual != name {
            self.interface_raw.entry(name).or_insert(raw);
        }
    }

    fn ingest_class(
        &mut self,
        c: &ClassNode,
        nested: bool,
        enclosing: &[&'static str],
        code: &'static str,
        ctx: Option<&FileSigCtx>,
    ) {
        let tn = c.name();
        let Some(name) = type_name_str(&tn) else {
            return;
        };
        // A genuine top-level decl (`class Time`) is a FILE-LEVEL declaration with
        // an EMPTY namespace. A LEXICALLY NESTED decl (`class Group` written
        // inside `class PrettyPrint`) ALSO has an empty namespace on its own node
        // (nesting is lexical, not embedded in the inner TypeName), so the
        // namespace check alone is insufficient — we must additionally know the
        // decl is file-level (`!nested`). Without this, `PrettyPrint::Group`,
        // `Benchmark::Report`, `Etc::Group` etc. would leak into the top-level set
        // and be wrongly singleton-witnessable (false positives on a project model
        // named `Group`/`Report`). Record only file-level, empty-namespace names.
        let authoritative = !nested && is_toplevel_name(&tn);
        if authoritative {
            self.toplevel_classes.insert(name);
        }
        let superclass = c
            .super_class()
            .and_then(|s| type_name_str(&s.name()));
        // ADR-0042 Slice 5: the superclass reference as WRITTEN, resolved (at
        // lookup time) in the OUTER lexical context — the enclosing chain
        // WITHOUT this class (the reference resolves a super clause in
        // `outer_context`). Issue #168: a project file stores the name as the
        // reference's `resolve_type_names` left it — `use`-mapped /
        // `::`-anchored via `written_ref_ctx`.
        let superclass_written = c
            .super_class()
            .and_then(|s| written_ref_ctx(ctx, &s.name()))
            .map(|w| (w, enclosing.to_vec()));
        // Issue #168: the superclass's type ARGUMENTS are member-level
        // references (`class D < Goo[Missing]`); the super NAME itself fails
        // the definition build instead of reaching the stub pass.
        let project = self.member_phase == MemberPhase::Project;
        let mut super_arg_names = Vec::new();
        let mut super_arg_refs = Vec::new();
        if let Some(sc) = c.super_class() {
            for arg in sc.args().iter() {
                if project {
                    collect_type_node_refs(&arg, ctx, &mut super_arg_refs);
                } else {
                    collect_type_node_names(&arg, ctx, &mut super_arg_names);
                }
            }
        }
        if project {
            super_arg_names.extend(super_arg_refs.iter().map(|r| r.name));
        }
        let mut entry = ClassEntry {
            superclass,
            superclass_written,
            ..Default::default()
        };
        entry.decl_type_params.push(c.type_params().iter().count());
        entry.type_param_required = Some(required_type_params(c.type_params()));
        entry.type_param_names = type_param_names(c.type_params());
        // ADR-0042 Slice 1: this decl's own qualified key, and the enclosing
        // context a NESTED decl within its members will qualify against.
        let qual = qualified_name(enclosing, &tn);
        self.known_type_names.insert(qual);
        if let Some(file) = self.current_definition_file() {
            self.definition_tracking.decl_first_file.entry(qual).or_insert(file);
            if c.super_class().is_some() {
                self.definition_tracking.decl_super_file.entry(qual).or_insert(file);
            }
        }
        if let Some((written, ctx)) = &entry.superclass_written {
            if let Some(sc) = c.super_class() {
                self.track_type_app(
                    TypeAppKind::Superclass,
                    qual,
                    written,
                    ctx,
                    type_app_args(sc.args(), code),
                );
            }
            let file = self.current_definition_file();
            Self::track_clause_in(
                &mut self.definition_tracking.superclass_clauses,
                qual,
                written,
                ctx,
                file,
            );
        }
        let child_enclosing: Vec<&'static str> =
            enclosing.iter().copied().chain(std::iter::once(qual)).collect();
        // ADR-0042 Slice 5: members below are ingested under the INNER lexical
        // context (this class included) — record it for member-level type-ref
        // resolution on the qualified path.
        entry.member_ctxs.push(child_enclosing.clone());
        Self::record_ref_names(&mut entry, super_arg_names.iter().copied());
        Self::record_instance_ref_names(&mut entry, &super_arg_names);
        self.track_project_type_refs(Some(qual), &super_arg_refs, &child_enclosing, code, true, 1);
        self.collect_members(c.members().iter(), &mut entry, &child_enclosing, code, ctx);
        self.merge_qualified(qual, entry.clone());
        self.short_to_qualified_push(name, qual);
        self.merge(name, entry, authoritative);
    }

    fn ingest_module(
        &mut self,
        m: &ModuleNode,
        nested: bool,
        enclosing: &[&'static str],
        code: &'static str,
        ctx: Option<&FileSigCtx>,
    ) {
        let tn = m.name();
        let Some(name) = type_name_str(&tn) else {
            return;
        };
        let authoritative = !nested && is_toplevel_name(&tn);
        if authoritative {
            self.toplevel_classes.insert(name);
        }
        let mut entry = ClassEntry {
            is_module: true,
            ..Default::default()
        };
        entry.decl_type_params.push(m.type_params().iter().count());
        entry.type_param_required = Some(required_type_params(m.type_params()));
        entry.type_param_names = type_param_names(m.type_params());
        // RBS resolves a module's self-type clause (`module PPMethods :
        // _PPMethodsRequired`) in the module's INNER lexical context
        // (`Environment#resolve_declaration` passes `inner_context` for
        // `self_types`, unlike a class's `< X` super clause, which uses the
        // outer context), so `module A : K` finds `A::K` before `::K` and
        // `module Ns::A : K` finds `::Ns::A::K` then `::K` (never `::Ns::K`).
        // Store the inner context with the clause so every reader resolves it
        // the same way (issue #1277). Issue #168: `use`-mapped / `::`-anchored
        // forms under a project ctx; the self-type's ARGS are member-level
        // references for the stub pass.
        let qual = qualified_name(enclosing, &tn);
        let inner_enclosing: Vec<&'static str> =
            enclosing.iter().copied().chain(std::iter::once(qual)).collect();
        let project = self.member_phase == MemberPhase::Project;
        let mut self_arg_names = Vec::new();
        let mut self_arg_refs = Vec::new();
        for st in m.self_types().iter() {
            if let Node::ModuleSelf(ms) = st {
                if let Some(w) = written_ref_ctx(ctx, &ms.name()) {
                    let pair = (w, inner_enclosing.clone());
                    if !entry.self_types_written.contains(&pair) {
                        entry.self_types_written.push(pair);
                    }
                }
                for arg in ms.args().iter() {
                    if project {
                        collect_type_node_refs(&arg, ctx, &mut self_arg_refs);
                    } else {
                        collect_type_node_names(&arg, ctx, &mut self_arg_names);
                    }
                }
            }
        }
        if project {
            self_arg_names.extend(self_arg_refs.iter().map(|r| r.name));
        }
        self.known_type_names.insert(qual);
        if let Some(file) = self.current_definition_file() {
            self.definition_tracking.decl_first_file.entry(qual).or_insert(file);
        }
        for st in m.self_types().iter() {
            if let Node::ModuleSelf(ms) = st {
                if let Some(w) = written_ref_ctx(ctx, &ms.name()) {
                    self.track_type_app(
                        TypeAppKind::SelfType,
                        qual,
                        w,
                        &inner_enclosing,
                        type_app_args(ms.args(), code),
                    );
                }
            }
        }
        for (written, ctx) in &entry.self_types_written {
            let file = self.current_definition_file();
            Self::track_clause_in(
                &mut self.definition_tracking.selftype_clauses,
                qual,
                written,
                ctx,
                file,
            );
        }
        // ADR-0042 Slice 5: see `ingest_class` — the inner member context.
        let child_enclosing = inner_enclosing;
        entry.member_ctxs.push(child_enclosing.clone());
        Self::record_ref_names(&mut entry, self_arg_names.iter().copied());
        Self::record_instance_ref_names(&mut entry, &self_arg_names);
        self.track_project_type_refs(Some(qual), &self_arg_refs, &child_enclosing, code, true, 1);
        self.collect_members(m.members().iter(), &mut entry, &child_enclosing, code, ctx);
        self.merge_qualified(qual, entry.clone());
        self.short_to_qualified_push(name, qual);
        self.merge(name, entry, authoritative);
    }

    /// Record one RBS attribute member's generated method(s) on `entry`.
    /// `reader`/`writer` say which halves the member declares; `kind` routes
    /// them to the instance or the singleton tables.
    ///
    /// The existence-only sets stay populated (they are the witness/completion
    /// substrate), but the member is also folded into the method tables exactly
    /// as RBS's `DefinitionBuilder#build_attribute` does: the reader is
    /// `() -> T`, the writer `(T name) -> T`, one overload each.
    #[allow(clippy::too_many_arguments)]
    fn record_attr(
        entry: &mut ClassEntry,
        kind: AttributeKind,
        name: &'static str,
        reader: bool,
        writer: bool,
        ty: &Node,
        code: &str,
        ctx: Option<&FileSigCtx>,
        enclosing: &[&'static str],
        b: &Builder,
        is_private: bool,
    ) {
        let (ret, nilable, ret_instance, ret_self, ret_void, ret_bot) = flat_type_return(ty, ctx);
        let param = retained_param_type(ty, code, ctx, enclosing, b);
        let return_form = normalized_written_form(ty, code, 0);
        let retained_return_shape = retained_const_type(ty, ctx, enclosing, b);
        let overload = |writer_half: bool| OverloadSignature {
            required_positionals: if writer_half { vec![param.clone()] } else { Vec::new() },
            optional_positionals: Vec::new(),
            required_positional_names: if writer_half { vec![Some(name)] } else { Vec::new() },
            optional_positional_names: Vec::new(),
            required_keywords: Vec::new(),
            optional_keywords: Vec::new(),
            rest_keyword: None,
            has_untyped_overload: false,
            has_rest_positionals: false,
            has_required_keywords: false,
            has_optional_keywords: false,
            has_rest_keywords: false,
            has_trailing_positionals: false,
            block_required: false,
            has_block: false,
            type_param_bounds: Vec::new(),
            type_param_names: Vec::new(),
            return_form: return_form.clone(),
            return_shape: retained_return_shape.clone(),
            implicitly_returns_nil: false,
            return_type: param.clone(),
            return_override: false,
            inferred_signature: false,
            pure_annotation: false,
        };
        let tuple_ret = match ty {
            Node::TupleType(t) => Some(t.types().iter().map(|e| return_shape(&e, ctx)).collect()),
            _ => None,
        };

        if kind == AttributeKind::Singleton {
            let mut record = |method: &'static str, writer_half: bool| {
                entry.original_declared_singletons.insert(method);
                entry.singleton_attr_methods.insert(method);
                if nilable {
                    entry.nilable_singleton_methods.insert(method);
                }
                if ret_void && !entry.singleton_methods.contains_key(method) {
                    entry.void_singleton_methods.insert(method);
                }
                if ret_bot && !entry.singleton_methods.contains_key(method) {
                    entry.bot_singleton_methods.insert(method);
                }
                if let Some(shapes) = tuple_ret.clone() {
                    entry.singleton_tuple_returns.entry(method).or_insert(shapes);
                }
                let argc = usize::from(writer_half);
                entry
                    .singleton_methods
                    .entry(method)
                    .or_insert((ret, Some((argc, Some(argc))), ret_instance));
                entry
                    .singleton_method_overloads
                    .entry(method)
                    .or_insert_with(|| vec![overload(writer_half)]);
            };
            if reader {
                record(name, false);
            }
            if writer {
                record(intern(&format!("{name}=")), true);
            }
            return;
        }

        let mut record = |method: &'static str, writer_half: bool| {
            entry.record_instance_source(method, b.decl_source_outside_core);
            entry.original_declared_methods.insert(method);
            entry.attr_methods.insert(method);
            if ret_void && !entry.methods.contains_key(method) {
                entry.void_methods.insert(method);
            }
            if ret_bot && !entry.methods.contains_key(method) {
                entry.bot_methods.insert(method);
            }
            if is_private && !entry.methods.contains_key(method) {
                entry.private_methods.insert(method);
            }
            if let Some(shapes) = tuple_ret.clone() {
                entry.tuple_returns.entry(method).or_insert(shapes);
            }
            let instance_ret = if ret.is_none() && (ret_instance || ret_self) {
                Some(SELF_RETURN)
            } else {
                ret
            };
            let argc = usize::from(writer_half);
            entry
                .methods
                .entry(method)
                .or_insert((instance_ret, Some((argc, Some(argc))), nilable));
            entry
                .method_overloads
                .entry(method)
                .or_insert_with(|| vec![overload(writer_half)]);
        };
        if reader {
            record(name, false);
        }
        if writer {
            record(intern(&format!("{name}=")), true);
        }
    }

    /// Upstream v0.4.2 (#1662): the ivar slot a non-singleton attribute
    /// member types (see [`ClassEntry::ivar_types`]).
    #[allow(clippy::too_many_arguments)]
    fn record_attr_ivar(
        entry: &mut ClassEntry,
        name: &str,
        ivar: ruby_rbs::node::AttrIvarName,
        ty: &Node,
        code: &str,
        ctx: Option<&FileSigCtx>,
        enclosing: &[&'static str],
        b: &Builder,
    ) {
        let key = match ivar {
            ruby_rbs::node::AttrIvarName::Unspecified => intern(&format!("@{name}")),
            ruby_rbs::node::AttrIvarName::Empty => return,
            ruby_rbs::node::AttrIvarName::Name(_) => "*",
        };
        let ty = retained_param_type(ty, code, ctx, enclosing, b);
        entry.ivar_types.entry(key).or_insert(ty);
    }

    /// Issue #168: record the collected member-level type references on
    /// `entry`, deduplicated — see [`ClassEntry::referenced_type_names`].
    fn record_ref_names(entry: &mut ClassEntry, names: impl IntoIterator<Item = &'static str>) {
        for n in names {
            if !entry.referenced_type_names.contains(&n) {
                entry.referenced_type_names.push(n);
            }
        }
    }

    /// The [`ClassEntry::instance_member_refs`] twin of
    /// [`Self::record_ref_names`] — deduped append.
    fn record_instance_ref_names(entry: &mut ClassEntry, names: &[&'static str]) {
        for &n in names {
            if !entry.instance_member_refs.contains(&n) {
                entry.instance_member_refs.push(n);
            }
        }
    }

    /// ADR-0042 Slice 1: record `qual` under `short`'s qualified-key list,
    /// deduplicated (a reopen ingests the same qualified key more than once).
    fn short_to_qualified_push(&mut self, short: &'static str, qual: &'static str) {
        let list = self.short_to_qualified.entry(short).or_default();
        if !list.contains(&qual) {
            list.push(qual);
        }
    }

    /// Fold method definitions and `include` directives from a member list into
    /// `entry`. Every instance method is recorded regardless of visibility (the
    /// existence check is about dispatch, and a private method still dispatches);
    /// visibility is recorded ASIDE in `private_methods` for the completion
    /// surface, which is the only consumer that must hide it.
    fn collect_members<'a>(
        &mut self,
        members: impl Iterator<Item = Node<'a>>,
        entry: &mut ClassEntry,
        enclosing: &[&'static str],
        code: &'static str,
        ctx: Option<&FileSigCtx>,
    ) {
        // A bare `private` / `public` member is a SECTION modifier: it applies to
        // every subsequent `def` in this body that does not carry its own
        // visibility. Body-local by construction — a nested class/module recurses
        // through `ingest_class`/`ingest_module`, which start a fresh loop.
        let mut section_private = false;
        let qual = enclosing.last().copied();
        for member in members {
            if !self.admit_member(qual, &member) {
                continue;
            }
            match member {
                Node::MethodDefinition(md) => {
                    let mname = intern(md.name().as_str());
                    let (ret, arity, nilable, ret_instance, ret_self, ret_void, ret_bot) =
                        method_signature(&md, ctx);
                    let block_ret = block_overload_return(&md, ctx);
                    // Collection-shape stage 2a/2c: the return the BLOCK-FREE
                    // overloads alone agree on, recorded only when a block
                    // overload also exists (otherwise it can add nothing the
                    // flat slot does not already carry).
                    let block_free_ret = block_free_overload_return(&md, ctx);
                    // The structured TUPLE return the flat `ret` slot above
                    // collapses to `None` (Slice 2 of the MultiWrite substrate).
                    let tuple_ret = tuple_return(&md, ctx);
                    // An explicit per-`def` visibility overrides the section
                    // modifier in force; `Unspecified` inherits it.
                    let is_private = match md.visibility() {
                        MethodDefinitionVisibility::Private => true,
                        MethodDefinitionVisibility::Public => false,
                        MethodDefinitionVisibility::Unspecified => section_private,
                    };
                    let kind = md.kind();
                    if md.overloading() {
                        if kind != MethodDefinitionKind::Singleton {
                            entry.overloading_declared_methods.insert(mname);
                        }
                        if kind != MethodDefinitionKind::Instance {
                            entry.overloading_declared_singletons.insert(mname);
                        }
                    } else {
                        if kind != MethodDefinitionKind::Singleton {
                            entry.original_declared_methods.insert(mname);
                        }
                        if kind != MethodDefinitionKind::Instance {
                            entry.original_declared_singletons.insert(mname);
                        }
                    }
                    if md.overloading() && self.member_phase == MemberPhase::Project {
                        if let Some(q) = qual {
                            if kind != MethodDefinitionKind::Singleton {
                                self.project_overloads.push((q, mname, false));
                                self.track_member_file((q, mname, false));
                            }
                            if kind != MethodDefinitionKind::Instance {
                                self.project_overloads.push((q, mname, true));
                                self.track_member_file((q, mname, true));
                            }
                        }
                    }
                    // Issue #168 (`collect_member_references`): an instance-side
                    // method's signature types feed the missing-referenced-type
                    // stub pass — `initialize` and `def self.x` are excluded
                    // (`validate_type_params` never reaches them), `def self?.x`
                    // contributes because its instance side exists.
                    if !matches!(kind, MethodDefinitionKind::Singleton) && mname != "initialize" {
                        let project = self.member_phase == MemberPhase::Project;
                        let mut names = Vec::new();
                        let mut refs = Vec::new();
                        for ov in md.overloads().iter() {
                            if let Node::MethodDefinitionOverload(ovn) = ov {
                                if let Node::MethodType(mt) = ovn.method_type() {
                                    if project {
                                        collect_method_type_refs(&mt, ctx, &mut refs);
                                    } else {
                                        collect_method_type_names(&mt, ctx, &mut names);
                                    }
                                }
                            }
                        }
                        if project {
                            names.extend(refs.iter().map(|r| r.name));
                        }
                        // A `| ...`-overloading member's own types are never
                        // resolved (`validate_type_params` skips it); only a
                        // plain member can fail the build on an unresolved ref.
                        if !md.overloading() {
                            self.track_project_type_refs(qual, &refs, enclosing, code, true, 0);
                        }
                        Self::record_ref_names(entry, names.clone());
                        // rigor-rs#493 item 12: an `...`-overloading member's
                        // own types are never resolved (the overlay's
                        // `String#tr: (Hash) | ...` keeps `String` buildable
                        // under a bare `class Hash` — probed against the
                        // oracle); a plain overload's are (a `Hash` overload
                        // on a non-`...` def fails the build). The type-param
                        // mismatch spread reads THIS set, not
                        // `referenced_type_names`, whose stub-pass contract
                        // keeps the `...` names.
                        if !md.overloading() {
                            for n in names {
                                if !entry.instance_member_refs.contains(&n) {
                                    entry.instance_member_refs.push(n);
                                }
                            }
                        }
                    }
                    // `def self.x` ⇒ Singleton; `def self?.x` ⇒ SingletonInstance
                    // (BOTH a class method AND an instance method); a plain
                    // `def x` ⇒ Instance. Record into the matching map(s).
                    if matches!(
                        kind,
                        MethodDefinitionKind::Instance
                            | MethodDefinitionKind::SingletonInstance
                    ) {
                        entry.record_instance_source(mname, self.decl_source_outside_core);
                        // rigor-rs#482: an overloading reopen's flat slot goes
                        // aside (`overloading_methods`) and is COMBINED with the
                        // original's at the merge; its block / tuple returns
                        // are not recorded, and the merge drops the original's
                        // (the reference picks among the prepended overloads
                        // by argument, which those slots cannot).
                        let overloading = md.overloading();
                        if ret_void && !overloading && !entry.methods.contains_key(mname) {
                            entry.void_methods.insert(mname);
                        }
                        if ret_bot && !overloading && !entry.methods.contains_key(mname) {
                            entry.bot_methods.insert(mname);
                        }
                        // Visibility rides the same first-write-wins gate as
                        // `void_methods`: it belongs to the definition being
                        // recorded, so a later reopen must not restate it.
                        // RBS makes a `def self?.x` instance half private.
                        let module_function = kind == MethodDefinitionKind::SingletonInstance;
                        if (is_private || module_function)
                            && !overloading
                            && !entry.methods.contains_key(mname)
                        {
                            entry.private_methods.insert(mname);
                        }
                        if let Some(shapes) = tuple_ret.clone().filter(|_| !overloading) {
                            entry.tuple_returns.entry(mname).or_insert(shapes);
                        }
                        // `-> instance` on an INSTANCE method means "an instance
                        // of the receiver's class" (rbs 4.1 rewrote several core
                        // returns this way, e.g. `Hash#compact: () -> ::Hash[K,
                        // V]` became `() -> instance`). The declaring class is
                        // the wrong answer under inheritance, so it rides the
                        // call-site sentinel like a `self` block return. The
                        // singleton path keeps its own `ret_instance` flag.
                        let instance_ret = if ret.is_none() && (ret_instance || ret_self) {
                            Some(SELF_RETURN)
                        } else {
                            ret
                        };
                        if overloading {
                            entry.overloading_methods.push((mname, (instance_ret, arity, nilable), ret_void, ret_bot));
                        } else {
                            entry.methods.entry(mname).or_insert((instance_ret, arity, nilable));
                            if let Some(br) = block_ret {
                                entry.block_returns.entry(mname).or_insert(br);
                            }
                            if let Some(bfr) = block_free_ret {
                                entry.block_free_returns.entry(mname).or_insert(bfr);
                            }
                        }
                        // ATM substrate (Slice 1): retain the per-overload,
                        // per-parameter shapes the merged arity path discards.
                        // First write wins on reopen — EXCEPT an OVERLOADING
                        // reopen (`def +: (BigDecimal) -> BigDecimal | ...`,
                        // RBS's trailing `...`), whose own overloads are kept
                        // aside and PREPENDED onto the base definition at the
                        // global merge (RBS overloading semantics).
                        if md.overloading() {
                            entry
                                .overloading_method_overloads
                                .push((mname, method_overloads(&md, code, ctx, enclosing, self)));
                        } else {
                            entry
                                .method_overloads
                                .entry(mname)
                                .or_insert_with(|| method_overloads(&md, code, ctx, enclosing, self));
                        }
                    }
                    if matches!(
                        kind,
                        MethodDefinitionKind::Singleton
                            | MethodDefinitionKind::SingletonInstance
                    ) {
                        let overloading = md.overloading();
                        // `String?` and `instance?` alike.
                        if nilable {
                            entry.nilable_singleton_methods.insert(mname);
                        }
                        if overloading {
                            entry.overloading_singletons.push((mname, (ret, arity, ret_instance), ret_void, ret_bot));
                        } else {
                            if ret_void && !entry.singleton_methods.contains_key(mname) {
                                entry.void_singleton_methods.insert(mname);
                            }
                            if ret_bot && !entry.singleton_methods.contains_key(mname) {
                                entry.bot_singleton_methods.insert(mname);
                            }
                            if let Some(shapes) = tuple_ret.clone() {
                                entry.singleton_tuple_returns.entry(mname).or_insert(shapes);
                            }
                            entry.singleton_methods.entry(mname).or_insert((ret, arity, ret_instance));
                            if let Some(bfr) = block_free_ret {
                                entry.singleton_block_free_returns.entry(mname).or_insert(bfr);
                            }
                        }
                        // ATM substrate: retain the class-method per-overload
                        // shapes so `call.argument-type-mismatch` can check a
                        // `CGI.parse(...)` class-method call site. Overloading
                        // reopens go aside, mirroring the instance path.
                        if md.overloading() {
                            entry
                                .overloading_singleton_overloads
                                .push((mname, method_overloads(&md, code, ctx, enclosing, self)));
                        } else {
                            entry
                                .singleton_method_overloads
                                .entry(mname)
                                .or_insert_with(|| method_overloads(&md, code, ctx, enclosing, self));
                        }
                    }
                }
                // ATTRIBUTE members (`attr_reader host: String?`). A reader
                // contributes `x`, a writer `x=`, an accessor both; `kind()`
                // splits instance from singleton (`attr_reader self.x`). The
                // existence/provenance sets stay populated while
                // `record_attr` folds the generated `() -> T` / `(T x) -> T`
                // shapes into the method tables.
                Node::AttrReader(a) => {
                    if a.kind() != AttributeKind::Singleton {
                        Self::record_attr_ivar(entry, a.name().as_str(), a.ivar_name(), &a.type_(), code, ctx, enclosing, self);
                    }
                    // Issue #168: a non-singleton attribute's TYPE is a
                    // member-level reference (`kind == :singleton` stands it
                    // down, exactly like `def self.x`).
                    if a.kind() != AttributeKind::Singleton {
                        let project = self.member_phase == MemberPhase::Project;
                        let mut names = Vec::new();
                        let mut refs = Vec::new();
                        if project {
                            collect_type_node_refs(&a.type_(), ctx, &mut refs);
                            names.extend(refs.iter().map(|r| r.name));
                        } else {
                            collect_type_node_names(&a.type_(), ctx, &mut names);
                        }
                        self.track_project_type_refs(qual, &refs, enclosing, code, true, 0);
                        Self::record_ref_names(entry, names.clone());
                        Self::record_instance_ref_names(entry, &names);
                    }
                    let name = intern(a.name().as_str());
                    let is_private = match a.visibility() {
                        AttributeVisibility::Private => true,
                        AttributeVisibility::Public => false,
                        AttributeVisibility::Unspecified => section_private,
                    };
                    Self::record_attr(
                        entry,
                        a.kind(),
                        name,
                        true,
                        false,
                        &a.type_(),
                        code,
                        ctx,
                        enclosing,
                        self,
                        is_private,
                    );
                }
                Node::AttrWriter(a) => {
                    if a.kind() != AttributeKind::Singleton {
                        Self::record_attr_ivar(entry, a.name().as_str(), a.ivar_name(), &a.type_(), code, ctx, enclosing, self);
                    }
                    if a.kind() != AttributeKind::Singleton {
                        let project = self.member_phase == MemberPhase::Project;
                        let mut names = Vec::new();
                        let mut refs = Vec::new();
                        if project {
                            collect_type_node_refs(&a.type_(), ctx, &mut refs);
                            names.extend(refs.iter().map(|r| r.name));
                        } else {
                            collect_type_node_names(&a.type_(), ctx, &mut names);
                        }
                        self.track_project_type_refs(qual, &refs, enclosing, code, true, 0);
                        Self::record_ref_names(entry, names.clone());
                        Self::record_instance_ref_names(entry, &names);
                    }
                    let name = intern(a.name().as_str());
                    let is_private = match a.visibility() {
                        AttributeVisibility::Private => true,
                        AttributeVisibility::Public => false,
                        AttributeVisibility::Unspecified => section_private,
                    };
                    Self::record_attr(
                        entry,
                        a.kind(),
                        name,
                        false,
                        true,
                        &a.type_(),
                        code,
                        ctx,
                        enclosing,
                        self,
                        is_private,
                    );
                }
                Node::AttrAccessor(a) => {
                    if a.kind() != AttributeKind::Singleton {
                        Self::record_attr_ivar(entry, a.name().as_str(), a.ivar_name(), &a.type_(), code, ctx, enclosing, self);
                    }
                    if a.kind() != AttributeKind::Singleton {
                        let project = self.member_phase == MemberPhase::Project;
                        let mut names = Vec::new();
                        let mut refs = Vec::new();
                        if project {
                            collect_type_node_refs(&a.type_(), ctx, &mut refs);
                            names.extend(refs.iter().map(|r| r.name));
                        } else {
                            collect_type_node_names(&a.type_(), ctx, &mut names);
                        }
                        self.track_project_type_refs(qual, &refs, enclosing, code, true, 0);
                        Self::record_ref_names(entry, names.clone());
                        Self::record_instance_ref_names(entry, &names);
                    }
                    let name = intern(a.name().as_str());
                    let is_private = match a.visibility() {
                        AttributeVisibility::Private => true,
                        AttributeVisibility::Public => false,
                        AttributeVisibility::Unspecified => section_private,
                    };
                    Self::record_attr(
                        entry,
                        a.kind(),
                        name,
                        true,
                        true,
                        &a.type_(),
                        code,
                        ctx,
                        enclosing,
                        self,
                        is_private,
                    );
                }
                Node::InstanceVariable(iv) => {
                    let ty = retained_param_type(&iv.type_(), code, ctx, enclosing, self);
                    let ivar = intern(iv.name().as_str());
                    entry.ivar_types.entry(ivar).or_insert(ty);
                    *entry.plain_ivar_counts.entry(ivar).or_default() += 1;
                    if let (Some(q), MemberPhase::Project) = (qual, self.member_phase) {
                        self.definition_tracking.ivar_keys.insert((q, ivar, false));
                    }
                }
                Node::ClassInstanceVariable(iv) => {
                    let ivar = intern(iv.name().as_str());
                    *entry.plain_civar_counts.entry(ivar).or_default() += 1;
                    if let (Some(q), MemberPhase::Project) = (qual, self.member_phase) {
                        self.definition_tracking.ivar_keys.insert((q, ivar, true));
                    }
                }
                Node::Include(inc) => {
                    // Issue #168: the type ARGUMENTS are member references;
                    // the mixin's own name fails the definition build instead
                    // of being stubbed (see `referenced_type_names`). They
                    // are also instance-def build inputs — `include G[Hash]`
                    // under a bare `class Hash` fails the includer on the
                    // reference (rigor-rs#493).
                    let project = self.member_phase == MemberPhase::Project;
                    let mut names = Vec::new();
                    let mut refs = Vec::new();
                    for arg in inc.args().iter() {
                        if project {
                            collect_type_node_refs(&arg, ctx, &mut refs);
                        } else {
                            collect_type_node_names(&arg, ctx, &mut names);
                        }
                    }
                    if project {
                        names.extend(refs.iter().map(|r| r.name));
                    }
                    self.track_project_type_refs(qual, &refs, enclosing, code, true, 1);
                    Self::record_instance_ref_names(entry, &names);
                    Self::record_ref_names(entry, names);
                    if let Some(modname) = type_name_str(&inc.name()) {
                        if !entry.includes.contains(&modname) {
                            entry.includes.push(modname);
                        }
                    }
                    // ADR-0042 Slice 5: the include reference as WRITTEN plus
                    // its INNER lexical context (`enclosing` here already
                    // includes the declaring class — it is the
                    // `child_enclosing` the ingest passed down). Issue #168:
                    // `use`-mapped / `::`-anchored under a project ctx.
                    if let Some(w) = written_ref_ctx(ctx, &inc.name()) {
                        if let Some(q) = qual {
                            self.track_type_app(
                                TypeAppKind::Mixin,
                                q,
                                w,
                                enclosing,
                                type_app_args(inc.args(), code),
                            );
                        }
                        let pair = (w, enclosing.to_vec());
                        if !entry.includes_written.contains(&pair) {
                            entry.includes_written.push(pair);
                        }
                        if let Some(q) = qual {
                            let file = self.current_definition_file();
                            Self::track_clause_in(
                                &mut self.definition_tracking.mixin_clauses,
                                q,
                                w,
                                enclosing,
                                file,
                            );
                        }
                    }
                }
                Node::Prepend(pre) => {
                    // `prepend M` inserts M AHEAD of this class in the MRO. For
                    // method EXISTENCE that is the same contribution as an
                    // `include`; the walks keep the ordering distinction so a
                    // first-definer-wins return lookup stays faithful.
                    let project = self.member_phase == MemberPhase::Project;
                    let mut names = Vec::new();
                    let mut refs = Vec::new();
                    for arg in pre.args().iter() {
                        if project {
                            collect_type_node_refs(&arg, ctx, &mut refs);
                        } else {
                            collect_type_node_names(&arg, ctx, &mut names);
                        }
                    }
                    if project {
                        names.extend(refs.iter().map(|r| r.name));
                    }
                    self.track_project_type_refs(qual, &refs, enclosing, code, true, 1);
                    Self::record_instance_ref_names(entry, &names);
                    Self::record_ref_names(entry, names);
                    if let Some(modname) = type_name_str(&pre.name()) {
                        if !entry.prepends.contains(&modname) {
                            entry.prepends.push(modname);
                        }
                    }
                    if let Some(w) = written_ref_ctx(ctx, &pre.name()) {
                        if let Some(q) = qual {
                            self.track_type_app(
                                TypeAppKind::Mixin,
                                q,
                                w,
                                enclosing,
                                type_app_args(pre.args(), code),
                            );
                        }
                        let pair = (w, enclosing.to_vec());
                        if !entry.prepends_written.contains(&pair) {
                            entry.prepends_written.push(pair);
                        }
                        if let Some(q) = qual {
                            let file = self.current_definition_file();
                            Self::track_clause_in(
                                &mut self.definition_tracking.mixin_clauses,
                                q,
                                w,
                                enclosing,
                                file,
                            );
                        }
                    }
                }
                Node::Extend(ext) => {
                    // `extend M` folds M's INSTANCE methods into this class
                    // object's SINGLETON surface (e.g. `SecureRandom extend
                    // Random::Formatter` ⇒ `SecureRandom.hex`). Record the
                    // module name; the singleton lookup resolves it conservatively
                    // (an unknown extended module ⇒ surface incomplete ⇒ silent).
                    let project = self.member_phase == MemberPhase::Project;
                    let mut names = Vec::new();
                    let mut refs = Vec::new();
                    for arg in ext.args().iter() {
                        if project {
                            collect_type_node_refs(&arg, ctx, &mut refs);
                        } else {
                            collect_type_node_names(&arg, ctx, &mut names);
                        }
                    }
                    if project {
                        names.extend(refs.iter().map(|r| r.name));
                    }
                    self.track_project_type_refs(qual, &refs, enclosing, code, false, 2);
                    Self::record_ref_names(entry, names);
                    if let Some(modname) = type_name_str(&ext.name()) {
                        if !entry.extends.contains(&modname) {
                            entry.extends.push(modname);
                        }
                    }
                    if let Some(w) = written_ref_ctx(ctx, &ext.name()) {
                        if let Some(q) = qual {
                            self.track_type_app(
                                TypeAppKind::Extend,
                                q,
                                w,
                                enclosing,
                                type_app_args(ext.args(), code),
                            );
                        }
                        let pair = (w, enclosing.to_vec());
                        // Repeated `extend`s are NOT deduplicated: RBS's
                        // `AncestorBuilder#mixin_ancestors` appends every one
                        // in declaration order, and `singleton_ancestors`
                        // unshifts each later module ahead of earlier ones, so
                        // the LAST written `extend` wins (rigor-rs#1367).
                        entry.extends_written.push(pair);
                        let retained_args: Vec<RetainedParamType> = ext
                            .args()
                            .iter()
                            .map(|arg| retained_param_type(&arg, code, ctx, enclosing, self))
                            .collect();
                        entry.extends_args.push(retained_args);
                        if let Some(q) = qual {
                            let file = self.current_definition_file();
                            Self::track_clause_in(
                                &mut self.definition_tracking.extend_clauses,
                                q,
                                w,
                                enclosing,
                                file,
                            );
                        }
                    }
                }
                Node::Alias(a) => {
                    // `alias new old` aliases a method to another. An INSTANCE
                    // alias (`alias size length`) feeds instance dispatch; a
                    // SINGLETON alias (`alias self.pwd self.getwd`) feeds the
                    // class-object surface. Record each into its own map.
                    let new_name = intern(a.new_name().as_str());
                    let old_name = intern(a.old_name().as_str());
                    if let (Some(q), MemberPhase::Project) = (qual, self.member_phase) {
                        self.definition_tracking.alias_decls.push((
                            q,
                            new_name,
                            old_name,
                            a.kind() == AliasKind::Singleton,
                        ));
                    }
                    match a.kind() {
                        AliasKind::Instance => {
                            entry.record_instance_source(new_name, self.decl_source_outside_core);
                            entry.original_declared_methods.insert(new_name);
                            entry.aliases.entry(new_name).or_insert(old_name);
                        }
                        AliasKind::Singleton => {
                            entry.original_declared_singletons.insert(new_name);
                            entry.singleton_aliases.entry(new_name).or_insert(old_name);
                        }
                    }
                }
                // Bare section modifiers. They carry no members of their own —
                // they flip the default visibility for what follows in this body.
                Node::Constant(c) => self.ingest_constant_decl(&c, enclosing, ctx),
                Node::Private(_) => section_private = true,
                Node::Public(_) => section_private = false,
                // A NESTED class/module declaration (e.g. `module PP; module
                // ObjectMixin; end; end`) must be registered too, by its simple
                // name — otherwise an `include` that references it leaves the
                // ancestor chain "incomplete", and the conservative gate would
                // stop witnessing absence for EVERY class whose chain passes
                // through the reopened owner (e.g. `Object include PP::ObjectMixin`
                // ⇒ all typo detection silently disabled). Registering nested
                // types by simple name keeps chains complete. (Simple-name
                // collisions only ever ADD methods, never witness false absence.)
                Node::Class(inner) => self.ingest_class(&inner, true, enclosing, code, ctx),
                Node::Module(inner) => self.ingest_module(&inner, true, enclosing, code, ctx),
                // A NESTED `type X = ...` / `interface _X ... end` folds into the
                // SAME global maps as a top-level one (ATM substrate), keyed by
                // simple name — consistent with how nested classes/modules are
                // registered by simple name above.
                Node::TypeAlias(ta) => self.ingest_type_alias(&ta, code, enclosing, ctx),
                Node::Interface(i) => self.ingest_interface(&i, enclosing, code, ctx),
                // A NESTED class/module alias (`class X = Y` inside a body) is
                // a known type and a name-resolution alias exactly like the
                // top-level form — the reference registers it under its
                // qualified name all the same.
                Node::ClassAlias(ca) => self.record_class_alias(
                    &ca.new_name(),
                    &ca.old_name(),
                    enclosing,
                ),
                Node::ModuleAlias(ma) => self.record_class_alias(
                    &ma.new_name(),
                    &ma.old_name(),
                    enclosing,
                ),
                Node::Global(g) => {
                    self.global_names.insert(intern(g.name().as_str()));
                }
                _ => {}
            }
        }
    }

    /// Merge an entry into the map (the same class can be reopened across files,
    /// though core mostly isn't). Methods/includes union; an explicit superclass
    /// wins over none.
    ///
    /// `authoritative` is `true` for a GENUINE top-level declaration (empty
    /// namespace, file-level). Such a declaration owns the short name's superclass
    /// identity: the FIRST authoritative write wins and, once made, blocks a
    /// nested/namespaced same-short-name twin from overwriting it — preventing the
    /// short-name-collapse superclass cycles (see [`Builder::super_claimed`]). A
    /// non-authoritative (nested) entry may only fill a still-empty, unclaimed
    /// slot. Methods / includes / singletons still union unconditionally (the
    /// method-existence surface is deliberately the collapsed union).
    fn merge(&mut self, name: &'static str, mut entry: ClassEntry, authoritative: bool) {
        let pending = OverloadMerge::take(self.classes.get(name), &mut entry);
        self.merge_inner(name, entry, authoritative);
        if let Some(slot) = self.classes.get_mut(name) {
            pending.apply(slot);
        }
    }

    /// [`Self::merge`] without the overloading-reopen fold (rigor-rs#482).
    fn merge_inner(&mut self, name: &'static str, mut entry: ClassEntry, authoritative: bool) {
        let claimed = self.super_claimed.contains(name);
        let slot = self.classes.entry(name).or_default();
        let entry_overloading_methods = std::mem::take(&mut entry.overloading_declared_methods);
        let entry_overloading_singletons = std::mem::take(&mut entry.overloading_declared_singletons);
        let entry_original_methods = std::mem::take(&mut entry.original_declared_methods);
        let entry_original_singletons = std::mem::take(&mut entry.original_declared_singletons);
        if authoritative {
            // The first top-level declaration's superclass (even implicit `Object`,
            // recorded `None` and defaulted in `finish`) is authoritative and may
            // overwrite a value a nested twin set earlier.
            if !claimed {
                slot.superclass = entry.superclass;
            }
        } else if slot.superclass.is_none() && !claimed {
            slot.superclass = entry.superclass;
        }
        slot.is_module |= entry.is_module;
        for (k, v) in entry.methods {
            let newly = !slot.methods.contains_key(k);
            slot.methods.entry(k).or_insert(v);
            if newly && entry.void_methods.contains(k) {
                slot.void_methods.insert(k);
            }
            if newly && entry.bot_methods.contains(k) {
                slot.bot_methods.insert(k);
            }
            if newly && entry.private_methods.contains(k) {
                slot.private_methods.insert(k);
            }
        }
        // Tuple returns ride the same first-write-wins reopen discipline as
        // `methods` (they are the same declaration's return, split across two
        // maps).
        for (k, v) in entry.tuple_returns {
            slot.tuple_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_tuple_returns {
            slot.singleton_tuple_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.method_overloads {
            let slot_has_original = slot.original_declared_methods.contains(k);
            match slot.method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e)
                    if entry_original_methods.contains(k) && !slot_has_original =>
                {
                    e.get_mut().extend(v);
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        // Overloading reopens (`def m: ... | ...`): PREPEND the reopen's own
        // overloads onto the base definition's list (RBS semantics — the
        // reference renders `Integer#+` as `BigDecimal | Integer | Float |
        // Rational | Complex`, bigdecimal's overload first). The vendored load
        // order is core-then-stdlib, so the base is already in the slot; a
        // base-less overloading reopen (no prior definition anywhere) is
        // inserted as-is (degraded, same as the old first-write behavior).
        for (k, v) in entry.overloading_method_overloads {
            match slot.method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let base = std::mem::take(e.get_mut());
                    let mut merged = v;
                    merged.extend(base);
                    *e.get_mut() = merged;
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (k, v) in entry.block_returns {
            slot.block_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.block_free_returns {
            slot.block_free_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_block_free_returns {
            slot.singleton_block_free_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_methods {
            let newly = !slot.singleton_methods.contains_key(k);
            slot.singleton_methods.entry(k).or_insert(v);
            if newly && entry.void_singleton_methods.contains(k) {
                slot.void_singleton_methods.insert(k);
            }
            if newly && entry.bot_singleton_methods.contains(k) {
                slot.bot_singleton_methods.insert(k);
            }
        }
        slot.nilable_singleton_methods.extend(entry.nilable_singleton_methods);
        for (k, v) in entry.singleton_method_overloads {
            let slot_has_original = slot.original_declared_singletons.contains(k);
            match slot.singleton_method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e)
                    if entry_original_singletons.contains(k) && !slot_has_original =>
                {
                    e.get_mut().extend(v);
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (k, v) in entry.overloading_singleton_overloads {
            match slot.singleton_method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let base = std::mem::take(e.get_mut());
                    let mut merged = v;
                    merged.extend(base);
                    *e.get_mut() = merged;
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (new_name, old_name) in entry.aliases {
            slot.aliases.entry(new_name).or_insert(old_name);
        }
        for (new_name, old_name) in entry.singleton_aliases {
            slot.singleton_aliases.entry(new_name).or_insert(old_name);
        }
        // Attribute members are pure existence, so a reopen simply unions them.
        slot.attr_methods.extend(entry.attr_methods);
        slot.singleton_attr_methods.extend(entry.singleton_attr_methods);
        for (k, v) in entry.instance_source_outside_core {
            *slot.instance_source_outside_core.entry(k).or_insert(true) &= v;
        }
        for (ivar, ty) in entry.ivar_types {
            slot.ivar_types.entry(ivar).or_insert(ty);
        }
        for name in entry.referenced_type_names {
            if !slot.referenced_type_names.contains(&name) {
                slot.referenced_type_names.push(name);
            }
        }
        for count in entry.decl_type_params {
            if !slot.decl_type_params.contains(&count) {
                slot.decl_type_params.push(count);
            }
        }
        for name in entry.instance_member_refs {
            if !slot.instance_member_refs.contains(&name) {
                slot.instance_member_refs.push(name);
            }
        }
        // rigor-rs#1400: mixin clauses belong to the authoritative top-level
        // declaration, not to a nested same-leaf twin. The short map merges
        // nested declarations by leaf name, so unioning a nested `Foo::Object`'s
        // `include Missing` (or `Foo::Kernel`'s `extend Missing`) into the
        // top-level entry made the top-level class's build look failed and
        // silenced `Kernel.zork` / `Integer.zork` / `String.zork`. Keep the
        // collapsed method-existence union, but let mixins come only from
        // authoritative declarations (a nested-only short key still keeps its
        // own mixins because `claimed` is false).
        let merge_mixins = authoritative || !claimed;
        if authoritative && !claimed {
            slot.prepends.clear();
            slot.includes.clear();
            slot.extends.clear();
            slot.self_types_written.clear();
        }
        if merge_mixins {
            for pre in entry.prepends {
                if !slot.prepends.contains(&pre) {
                    slot.prepends.push(pre);
                }
            }
            for inc in entry.includes {
                if !slot.includes.contains(&inc) {
                    slot.includes.push(inc);
                }
            }
            for ext in entry.extends {
                if !slot.extends.contains(&ext) {
                    slot.extends.push(ext);
                }
            }
            // rigor-rs#1223: the short-key entry carries the module's written
            // self-types too, so the short singleton-surface witness can resolve
            // an extended module's alias originals through them.
            for pair in entry.self_types_written {
                if !slot.self_types_written.contains(&pair) {
                    slot.self_types_written.push(pair);
                }
            }
        }
        slot.overloading_declared_methods.extend(entry_overloading_methods);
        slot.overloading_declared_singletons.extend(entry_overloading_singletons);
        slot.original_declared_methods.extend(entry_original_methods);
        slot.original_declared_singletons.extend(entry_original_singletons);
        // Record the authoritative superclass claim AFTER the `slot` borrow of
        // `self.classes` is done (disjoint field).
        if authoritative {
            self.super_claimed.insert(name);
        }
    }

    /// ADR-0042 Slice 1: union-merge `entry` into `self.qualified` under
    /// `qual`. A simple twin of the union half of [`Self::merge`] — no
    /// `authoritative`/`super_claimed` cycle-avoidance is needed because a
    /// qualified key never collides across distinct classes (each lexical
    /// nesting path is unique), so there is no short-name-collapse superclass
    /// cycle to guard against here.
    fn merge_qualified(&mut self, qual: &'static str, mut entry: ClassEntry) {
        let pending = OverloadMerge::take(self.qualified.get(qual), &mut entry);
        self.merge_qualified_inner(qual, entry);
        if let Some(slot) = self.qualified.get_mut(qual) {
            pending.apply(slot);
        }
    }

    /// [`Self::merge_qualified`] without the overloading-reopen fold
    /// (rigor-rs#482).
    fn merge_qualified_inner(&mut self, qual: &'static str, mut entry: ClassEntry) {
        let slot = self.qualified.entry(qual).or_default();
        let entry_overloading_methods = std::mem::take(&mut entry.overloading_declared_methods);
        let entry_overloading_singletons = std::mem::take(&mut entry.overloading_declared_singletons);
        let entry_original_methods = std::mem::take(&mut entry.original_declared_methods);
        let entry_original_singletons = std::mem::take(&mut entry.original_declared_singletons);
        if slot.type_param_required.is_none() {
            slot.type_param_required = entry.type_param_required;
        }
        if slot.type_param_names.is_empty() {
            slot.type_param_names = entry.type_param_names;
        }
        for (ivar, n) in &entry.plain_ivar_counts {
            *slot.plain_ivar_counts.entry(ivar).or_default() += n;
        }
        for (ivar, n) in &entry.plain_civar_counts {
            *slot.plain_civar_counts.entry(ivar).or_default() += n;
        }
        if slot.superclass.is_none() {
            slot.superclass = entry.superclass;
            // ADR-0042 Slice 5: the written reference travels WITH the leaf
            // slot (both come from the same `< X` clause), so the two stay
            // first-write-paired.
            slot.superclass_written = entry.superclass_written;
        }
        // ADR-0042 Slice 5: written include refs and member contexts union
        // across reopens, deduped (a reopen re-ingests the same pair).
        for pair in entry.includes_written {
            if !slot.includes_written.contains(&pair) {
                slot.includes_written.push(pair);
            }
        }
        for pair in entry.prepends_written {
            if !slot.prepends_written.contains(&pair) {
                slot.prepends_written.push(pair);
            }
        }
        for pair in entry.self_types_written {
            if !slot.self_types_written.contains(&pair) {
                slot.self_types_written.push(pair);
            }
        }
        for ctx in entry.member_ctxs {
            if !slot.member_ctxs.contains(&ctx) {
                slot.member_ctxs.push(ctx);
            }
        }
        // Issue #168: member-level type references union across reopens,
        // deduped — the missing-referenced-type scan reads them.
        for name in entry.referenced_type_names {
            if !slot.referenced_type_names.contains(&name) {
                slot.referenced_type_names.push(name);
            }
        }
        for count in entry.decl_type_params {
            if !slot.decl_type_params.contains(&count) {
                slot.decl_type_params.push(count);
            }
        }
        for name in entry.instance_member_refs {
            if !slot.instance_member_refs.contains(&name) {
                slot.instance_member_refs.push(name);
            }
        }
        slot.is_module |= entry.is_module;
        for (k, v) in entry.methods {
            let newly = !slot.methods.contains_key(k);
            slot.methods.entry(k).or_insert(v);
            if newly && entry.void_methods.contains(k) {
                slot.void_methods.insert(k);
            }
            if newly && entry.bot_methods.contains(k) {
                slot.bot_methods.insert(k);
            }
            if newly && entry.private_methods.contains(k) {
                slot.private_methods.insert(k);
            }
        }
        // Tuple returns ride the same first-write-wins reopen discipline as
        // `methods` (they are the same declaration's return, split across two
        // maps).
        for (k, v) in entry.tuple_returns {
            slot.tuple_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_tuple_returns {
            slot.singleton_tuple_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.method_overloads {
            let slot_has_original = slot.original_declared_methods.contains(k);
            match slot.method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e)
                    if entry_original_methods.contains(k) && !slot_has_original =>
                {
                    e.get_mut().extend(v);
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (k, v) in entry.overloading_method_overloads {
            match slot.method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let base = std::mem::take(e.get_mut());
                    let mut merged = v;
                    merged.extend(base);
                    *e.get_mut() = merged;
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (k, v) in entry.block_returns {
            slot.block_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.block_free_returns {
            slot.block_free_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_block_free_returns {
            slot.singleton_block_free_returns.entry(k).or_insert(v);
        }
        for (k, v) in entry.singleton_methods {
            let newly = !slot.singleton_methods.contains_key(k);
            slot.singleton_methods.entry(k).or_insert(v);
            if newly && entry.void_singleton_methods.contains(k) {
                slot.void_singleton_methods.insert(k);
            }
            if newly && entry.bot_singleton_methods.contains(k) {
                slot.bot_singleton_methods.insert(k);
            }
        }
        slot.nilable_singleton_methods.extend(entry.nilable_singleton_methods);
        for (k, v) in entry.singleton_method_overloads {
            let slot_has_original = slot.original_declared_singletons.contains(k);
            match slot.singleton_method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e)
                    if entry_original_singletons.contains(k) && !slot_has_original =>
                {
                    e.get_mut().extend(v);
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (k, v) in entry.overloading_singleton_overloads {
            match slot.singleton_method_overloads.entry(k) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let base = std::mem::take(e.get_mut());
                    let mut merged = v;
                    merged.extend(base);
                    *e.get_mut() = merged;
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                }
            }
        }
        for (new_name, old_name) in entry.aliases {
            slot.aliases.entry(new_name).or_insert(old_name);
        }
        for (new_name, old_name) in entry.singleton_aliases {
            slot.singleton_aliases.entry(new_name).or_insert(old_name);
        }
        // Attribute members are pure existence, so a reopen simply unions them.
        slot.attr_methods.extend(entry.attr_methods);
        slot.singleton_attr_methods.extend(entry.singleton_attr_methods);
        for (k, v) in entry.instance_source_outside_core {
            *slot.instance_source_outside_core.entry(k).or_insert(true) &= v;
        }
        for (ivar, ty) in entry.ivar_types {
            slot.ivar_types.entry(ivar).or_insert(ty);
        }
        for pre in entry.prepends {
            if !slot.prepends.contains(&pre) {
                slot.prepends.push(pre);
            }
        }
        for inc in entry.includes {
            if !slot.includes.contains(&inc) {
                slot.includes.push(inc);
            }
        }
        for ext in entry.extends {
            if !slot.extends.contains(&ext) {
                slot.extends.push(ext);
            }
        }
        // Written extend refs append in declaration order across reopens (and
        // repeated `extend`s stay in place) so the LAST written one wins in the
        // chronological singleton layers, matching RBS's `each_decl` order
        // (rigor-rs#1367). Their type arguments ride the same index.
        for (pair, args) in entry
            .extends_written
            .into_iter()
            .zip(entry.extends_args.into_iter().chain(std::iter::repeat_with(Vec::new)))
        {
            slot.extends_written.push(pair);
            slot.extends_args.push(args);
        }
        slot.overloading_declared_methods.extend(entry_overloading_methods);
        slot.overloading_declared_singletons.extend(entry_overloading_singletons);
        slot.original_declared_methods.extend(entry_original_methods);
        slot.original_declared_singletons.extend(entry_original_singletons);
    }

    /// Resolve an interface `include` reference over the loaded declarations,
    /// mirroring the RBS `TypeNameResolver` lookup
    /// ([`CoreData::resolve_type_name_rbs`]'s rule).
    fn resolve_interface_ref(&self, written: &str, ctx: &[&'static str]) -> Option<&'static str> {
        if let Some(abs) = written.strip_prefix("::") {
            if let Some(&k) = self.known_type_names.get(abs) {
                return Some(k);
            }
            return self.class_alias_targets.get_key_value(abs).map(|(&k, _)| k);
        }
        for scope in ctx.iter().rev() {
            let cand = format!("{scope}::{written}");
            if let Some(&k) = self.known_type_names.get(cand.as_str()) {
                return Some(k);
            }
            if let Some((&k, _)) = self.class_alias_targets.get_key_value(cand.as_str()) {
                return Some(k);
            }
        }
        if let Some(&k) = self.known_type_names.get(written) {
            return Some(k);
        }
        self.class_alias_targets
            .get_key_value(written)
            .map(|(&k, _)| k)
    }

    /// rigor-rs#1402: the interface a class/module header clause names, resolved
    /// through the lexical/alias resolver (never a leaf fallback); `None` when
    /// the target is a class/module or cannot be resolved.
    fn header_interface_target(&self, w: &str, ctx: &[&'static str]) -> Option<&'static str> {
        let t = self.resolve_header_ref(w, ctx)?;
        if self.qualified.contains_key(t) {
            return None;
        }
        let leaf = t.rsplit("::").next().unwrap_or(t);
        (leaf.starts_with('_') || self.interface_raw.contains_key(t)).then_some(t)
    }

    /// rigor-rs#1402: RBS's `AncestorBuilder#interface_ancestors` order —
    /// the interface itself, then each included interface's own subtree in
    /// reverse declaration order. A cycle or an unresolvable include fails.
    fn interface_sequence(
        &self,
        key: &'static str,
        visiting: &mut Vec<&'static str>,
        out: &mut Vec<&'static str>,
    ) -> Result<(), InterfaceImportFailure> {
        if visiting.contains(&key) {
            return Err(InterfaceImportFailure::RecursiveAncestor);
        }
        visiting.push(key);
        out.push(key);
        let mut result = Ok(());
        if let Some(raw) = self.interface_raw.get(key) {
            for (w, ctx) in raw.includes.iter().rev() {
                let leaf = w.rsplit("::").next().unwrap_or(w);
                if !leaf.starts_with('_') {
                    continue;
                }
                let Some(target) = self.resolve_interface_ref(w, ctx) else {
                    result = Err(InterfaceImportFailure::MissingInclude);
                    break;
                };
                if self.qualified.contains_key(target) {
                    result = Err(InterfaceImportFailure::MissingInclude);
                    break;
                }
                if let Err(e) = self.interface_sequence(target, visiting, out) {
                    result = Err(e);
                    break;
                }
            }
        } else if self.qualified.contains_key(key) {
            result = Err(InterfaceImportFailure::MissingInclude);
        }
        visiting.pop();
        result
    }

    /// rigor-rs#1402: import one interface's OWN methods and aliases the way
    /// RBS's `import_methods` does: an alias resolves against methods already
    /// imported in this `new_methods` table (earlier interfaces in the
    /// sequence, plus this interface's own methods ordered by `Sorter`), then
    /// the receiver definition's accumulated methods (`base_contains`), then
    /// (for module self-types) nothing else. Adding the names after validation
    /// matches RBS's sorted own-method import.
    fn import_interface_own_methods(
        &self,
        key: &'static str,
        new_methods: &mut HashSet<&'static str>,
        base_contains: &mut dyn FnMut(&'static str) -> bool,
    ) -> Result<(), InterfaceImportFailure> {
        let Some(raw) = self.interface_raw.get(key) else {
            if self.qualified.contains_key(key) {
                return Err(InterfaceImportFailure::MissingInclude);
            }
            return Ok(());
        };
        if alias_cycle_over_own_edges(raw.aliases.iter().copied()) {
            return Err(InterfaceImportFailure::AliasCycle);
        }
        let own_contains = |name: &str| {
            raw.own_methods.contains(&name)
                || raw.aliases.iter().any(|&(new_name, _)| new_name == name)
        };
        for &(new_name, old_name) in &raw.aliases {
            // A self-alias (`alias p p`) is a one-node SCC: RBS resolves its
            // original only outside the alias's own name.
            let resolved_inside = old_name != new_name && own_contains(old_name);
            if !resolved_inside
                && !new_methods.contains(old_name)
                && !base_contains(old_name)
            {
                return Err(InterfaceImportFailure::UnknownMethodAlias {
                    interface: key,
                    new_name,
                    old_name,
                });
            }
        }
        for &name in &raw.own_methods {
            new_methods.insert(name);
        }
        for &(new_name, _) in &raw.aliases {
            new_methods.insert(new_name);
        }
        Ok(())
    }

    /// rigor-rs#1402: a module self-type `: _I` is RBS's `define_interface`,
    /// which imports `_I`'s included interfaces first (in
    /// `interface_ancestors` order) and `_I`'s own methods last.
    fn interface_definition_import_fails(
        &self,
        root: &'static str,
        base_contains: &mut dyn FnMut(&'static str) -> bool,
    ) -> Option<InterfaceImportFailure> {
        let mut visiting = Vec::new();
        let mut sequence = Vec::new();
        if let Err(e) = self.interface_sequence(root, &mut visiting, &mut sequence) {
            return Some(e);
        }
        let mut new_methods: HashSet<&'static str> = HashSet::new();
        for iface in sequence[1..].iter().copied().chain(std::iter::once(root)) {
            if let Err(e) =
                self.import_interface_own_methods(iface, &mut new_methods, base_contains)
            {
                return Some(e);
            }
        }
        None
    }

    /// rigor-rs#1402: a class/module `include`/`prepend`/`extend` of an
    /// interface imports the direct interface and all its ancestors in RBS's
    /// `define_instance` / `build_singleton0` order (`all_interfaces`:
    /// interface own methods BEFORE its ancestors' own methods), resolving
    /// each alias against the receiver's already-built surface too. This is
    /// the reference's rule, not a per-interface check.
    fn interface_mixin_import_fails(
        &self,
        qual: &'static str,
        singleton: bool,
        interface_memo: &mut InterfaceMemo,
    ) -> Option<InterfaceImportFailure> {
        let entry = self.qualified.get(qual)?;
        let mut targets: Vec<&'static str> = Vec::new();
        if singleton {
            for (w, ctx) in &entry.extends_written {
                if let Some(t) = self.header_interface_target(w, ctx) {
                    targets.push(t);
                }
            }
        } else {
            for (w, ctx) in entry.includes_written.iter().chain(&entry.prepends_written) {
                if let Some(t) = self.header_interface_target(w, ctx) {
                    targets.push(t);
                }
            }
        }
        if targets.is_empty() {
            return None;
        }
        let mut new_methods: HashSet<&'static str> = HashSet::new();
        for target in targets {
            let mut visiting = Vec::new();
            let mut sequence = Vec::new();
            if let Err(e) = self.interface_sequence(target, &mut visiting, &mut sequence) {
                return Some(e);
            }
            for iface in sequence {
                let mut base_contains = |old: &'static str| {
                    self.interface_base_contains(qual, singleton, old, interface_memo)
                };
                if let Err(e) =
                    self.import_interface_own_methods(iface, &mut new_methods, &mut base_contains)
                {
                    return Some(e);
                }
            }
        }
        None
    }

    /// rigor-rs#1402: the receiver's `definition.methods` at the point its
    /// interface mixins are imported — superclass + earlier included modules
    /// for the instance side (module self-types + earlier included modules for
    /// a module), singleton superclass + earlier extended modules for the
    /// singleton side. The definition's own members and prepends are defined
    /// AFTER its interfaces, so they are deliberately absent.
    fn interface_base_contains(
        &self,
        qual: &'static str,
        singleton: bool,
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        let Some(entry) = self.qualified.get(qual) else {
            return true;
        };
        if singleton {
            if entry.is_module {
                if self.build_instance_methods_contains(
                    "Module",
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ) {
                    return true;
                }
            } else if qual == "BasicObject" {
                if self.build_instance_methods_contains(
                    "Class",
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                ) {
                    return true;
                }
            } else {
                let sup = match &entry.superclass_written {
                    Some((w, ctx)) => match self.resolve_header_ref(w, ctx) {
                        Some(s) => s,
                        None => return true,
                    },
                    None => match self.qualified.get_key_value("Object") {
                        Some((&object, _)) => object,
                        None => return true,
                    },
                };
                if self.qualified.get(sup).is_some_and(|e| !e.is_module)
                    && self.singleton_definition_surface_contains(
                        sup,
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    )
                {
                    return true;
                }
            }
            for (w, ctx) in &entry.extends_written {
                if let Some(t) = self.resolve_header_ref(w, ctx) {
                    if self.qualified.get(t).is_some_and(|e| e.is_module)
                        && self.define_instance_surface_contains(
                            t,
                            old,
                            interface_memo,
                            &mut HashSet::new(),
                        )
                    {
                        return true;
                    }
                }
            }
            return false;
        }
        if entry.is_module {
            if entry.self_types_written.is_empty() {
                if let Some((&object, _)) = self.qualified.get_key_value("Object") {
                    if self.build_instance_methods_contains(
                        object,
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    ) {
                        return true;
                    }
                }
            } else {
                for (w, ctx) in &entry.self_types_written {
                    let leaf = w.rsplit("::").next().unwrap_or(w);
                    match self.resolve_header_ref(w, ctx) {
                        Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                            if self.interface_surface_contains(t, old, interface_memo) {
                                return true;
                            }
                        }
                        Some(t) if self.qualified.contains_key(t) => {
                            if self.build_instance_methods_contains(
                                t,
                                old,
                                interface_memo,
                                &mut HashSet::new(),
                            ) {
                                return true;
                            }
                        }
                        _ => return true,
                    }
                }
            }
        } else if qual != "BasicObject" {
            let sup = match &entry.superclass_written {
                Some((w, ctx)) => match self.resolve_header_ref(w, ctx) {
                    Some(s) => s,
                    None => return true,
                },
                None => match self.qualified.get_key_value("Object") {
                    Some((&object, _)) => object,
                    None => return true,
                },
            };
            if self.qualified.get(sup).is_some_and(|e| !e.is_module)
                && self.build_instance_methods_contains(
                    sup,
                    old,
                    interface_memo,
                    &mut HashSet::new(),
                )
            {
                return true;
            }
        }
        for (w, ctx) in &entry.includes_written {
            if let Some(t) = self.resolve_header_ref(w, ctx) {
                if self.qualified.get(t).is_some_and(|e| e.is_module)
                    && self.define_instance_surface_contains(
                        t,
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    )
                {
                    return true;
                }
            }
        }
        false
    }

    /// rigor-rs#1402: the accumulated `definition.methods` of a module's
    /// earlier self-type clauses (RBS's `build_instance` pre-imports each
    /// before `define_interface` validates the next).
    fn self_type_base_contains(
        &self,
        earlier: &[(&'static str, Vec<&'static str>)],
        old: &'static str,
        interface_memo: &mut InterfaceMemo,
    ) -> bool {
        for (w, ctx) in earlier {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            match self.resolve_header_ref(w, ctx) {
                Some(t) if leaf.starts_with('_') || self.interface_raw.contains_key(t) => {
                    if self.interface_surface_contains(t, old, interface_memo) {
                        return true;
                    }
                }
                Some(t) if self.qualified.contains_key(t) => {
                    if self.define_instance_surface_contains(
                        t,
                        old,
                        interface_memo,
                        &mut HashSet::new(),
                    ) {
                        return true;
                    }
                }
                _ => return true,
            }
        }
        false
    }

    /// rigor-rs#1402: the exact `rbs.coverage.definition-build-failed` tuple
    /// when the failure is an interface alias with a recorded project file.
    fn interface_import_failure_exact(
        &self,
        qual: &'static str,
        failure: InterfaceImportFailure,
    ) -> Option<InterfaceAliasFailure> {
        match failure {
            InterfaceImportFailure::UnknownMethodAlias {
                interface,
                new_name,
                old_name,
            } => {
                let raw = self.interface_raw.get(interface)?;
                let file = raw.alias_files.iter().find_map(|&(n, o, f)| {
                    (n == new_name && o == old_name).then_some(f)
                })?;
                Some(InterfaceAliasFailure {
                    error_class: "RBS::UnknownMethodAliasError",
                    member: intern(&format!("::{qual}")),
                    files: vec![file],
                })
            }
            _ => None,
        }
    }

    /// Flatten one interface's declared methods and aliases over its included
    /// interfaces. `None` marks a cyclic or unresolvable include graph or an
    /// alias whose original no surface member declares (the reference's
    /// `build_interface` raises there, so callers must decline).
    ///
    /// rigor-rs#1281: the surface is built with a set for membership and an
    /// alias worklist (one step per alias, no fixpoint passes), and the result
    /// is cached in `memo` so callers can share one flattening across many
    /// queries.
    fn flatten_interface_methods(
        &self,
        key: &'static str,
        memo: &mut InterfaceMemo,
    ) -> Option<Arc<InterfaceSurface>> {
        if let Some(cached) = memo.surfaces.get(key) {
            return cached.clone();
        }
        if !memo.visiting.insert(key) {
            return None;
        }
        let Some(raw) = self.interface_raw.get(key) else {
            memo.visiting.remove(key);
            // A synthesized interface stub has a leaf key only and is an empty
            // interface; a class/module cannot satisfy an interface include.
            let out = if self.qualified.contains_key(key) {
                None
            } else {
                Some(Arc::new(InterfaceSurface::default()))
            };
            memo.surfaces.insert(key, out.clone());
            return out;
        };
        let mut names: Vec<&'static str> = Vec::new();
        let mut members: HashSet<&'static str> = HashSet::new();
        let mut signatures = InterfaceMembers {
            member_ctxs: raw.members.member_ctxs.clone(),
            project: raw.members.project,
            ..Default::default()
        };
        let mut ok = true;
        // RBS's `interface_ancestors` visits the last `include` first.
        for (w, ctx) in raw.includes.iter().rev() {
            let leaf = w.rsplit("::").next().unwrap_or(w);
            if !leaf.starts_with('_') {
                // A module/class/alias name included into an interface is
                // silently ignored upstream.
                continue;
            }
            let Some(target) = self.resolve_interface_ref(w, ctx) else {
                ok = false;
                break;
            };
            match self.flatten_interface_methods(target, memo) {
                Some(sub) => {
                    for &n in &sub.names {
                        if members.insert(n) {
                            names.push(n);
                        }
                    }
                    for &n in &sub.names {
                        if sub.signatures.methods.contains_key(n) {
                            merge_interface_member(&mut signatures, n, &sub.signatures, target);
                        }
                    }
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            for &n in &raw.own_methods {
                if members.insert(n) {
                    names.push(n);
                }
                if raw.members.methods.contains_key(n) {
                    merge_interface_member(&mut signatures, n, &raw.members, key);
                }
            }
            // RBS's `Methods::Sorter` checks the interface's OWN alias edges
            // before resolving originals: a cycle of two or more distinct names
            // raises `RecursiveAliasDefinitionError` even when an included
            // interface supplies one of the names. A self-alias is a singleton
            // SCC and stays buildable when inherited.
            if alias_cycle_over_own_edges(raw.aliases.iter().copied()) {
                ok = false;
            }
        }
        if ok {
            // RBS's `MethodBuilder` orders interface aliases by their
            // originals; this worklist reaches the same closure in the same
            // declaration order as the old fixpoint, resolving each alias once
            // instead of one full pass per alias-chain link. A pure cycle or
            // unknown original stays unresolved (the reference raises
            // `UnknownMethodAliasError` / `RecursiveAliasDefinitionError`).
            let mut by_old: HashMap<&'static str, Vec<usize>> = HashMap::new();
            for (idx, &(_, old)) in raw.aliases.iter().enumerate() {
                by_old.entry(old).or_default().push(idx);
            }
            let mut current: BTreeSet<usize> = BTreeSet::new();
            let mut next: BTreeSet<usize> = BTreeSet::new();
            for &n in &names {
                if let Some(ready) = by_old.remove(n) {
                    current.extend(ready);
                }
            }
            let mut resolved = 0usize;
            while !current.is_empty() {
                while let Some(idx) = current.pop_first() {
                    resolved += 1;
                    let (new_name, old_name) = raw.aliases[idx];
                    // RBS's alias definition copies the original method's
                    // overloads/type defs (and annotations), so the signature
                    // tables follow the same closure as the name set.
                    if let Some(&slot) = signatures.methods.get(old_name) {
                        signatures.methods.insert(new_name, slot);
                    }
                    if let Some(ov) = signatures.method_overloads.get(old_name).cloned() {
                        signatures.method_overloads.insert(new_name, ov);
                    }
                    if let Some(shapes) = signatures.tuple_returns.get(old_name).cloned() {
                        signatures.tuple_returns.insert(new_name, shapes);
                    }
                    if let Some(&ret) = signatures.block_returns.get(old_name) {
                        signatures.block_returns.insert(new_name, ret);
                    }
                    if let Some(&ret) = signatures.block_free_returns.get(old_name) {
                        signatures.block_free_returns.insert(new_name, ret);
                    }
                    if signatures.void_methods.contains(old_name) {
                        signatures.void_methods.insert(new_name);
                    }
                    if signatures.bot_methods.contains(old_name) {
                        signatures.bot_methods.insert(new_name);
                    }
                    if let Some(&owner) = signatures.owners.get(old_name) {
                        signatures.owners.insert(new_name, owner);
                    }
                    if members.insert(new_name) {
                        names.push(new_name);
                        if let Some(ready) = by_old.remove(new_name) {
                            for j in ready {
                                if j > idx {
                                    current.insert(j);
                                } else {
                                    next.insert(j);
                                }
                            }
                        }
                    }
                }
                current = std::mem::take(&mut next);
            }
            if resolved != raw.aliases.len() {
                ok = false;
            }
        }
        memo.visiting.remove(key);
        let out = ok.then(|| {
            Arc::new(InterfaceSurface {
                names,
                members,
                signatures: Arc::new(signatures),
            })
        });
        memo.surfaces.insert(key, out.clone());
        out
    }

    fn flattened_interface_data(&self) -> InterfaceTables {
        let mut memo = InterfaceMemo::default();
        let mut names_out = HashMap::new();
        let mut sig_out = HashMap::new();
        let keys: Vec<&'static str> = self.interface_raw.keys().copied().collect();
        for key in keys {
            if let Some(surface) = self.flatten_interface_methods(key, &mut memo) {
                names_out.insert(key, surface.names.clone());
                sig_out.insert(key, surface.signatures.clone());
            }
        }
        (names_out, sig_out)
    }

    /// Finish: apply implicit-`Object` superclass defaulting (every class except
    /// `BasicObject` and modules implicitly inherits `Object` when no `< X` was
    /// given) and return the class map plus the set of names declared at genuine
    /// top level (defect 2).
    fn finish(mut self) -> BuiltData {
        let object = intern("Object");
        let basic = intern("BasicObject");
        // A module has no superclass; only *classes* default to Object. We can't
        // perfectly distinguish here, but the curated set's modules (Kernel,
        // Comparable, Enumerable) all legitimately have no class-superclass, and
        // giving a module an Object super would only *add* methods to its chain
        // (never falsely witness absence) — yet to stay precise we skip the
        // known modules.
        let modules: HashSet<&'static str> = ["Kernel", "Comparable", "Enumerable"]
            .into_iter()
            .map(intern)
            .collect();
        for (&name, entry) in self.classes.iter_mut() {
            if entry.superclass.is_none() && name != basic && !modules.contains(name) {
                entry.superclass = Some(object);
            }
        }
        // `type_names` is the WIDER set (`has_type_name? || aliased_name?`,
        // #168): `known_type_names` mirrors the resolver's `all_names` (no
        // alias names — a tail `has_type_name?` must miss them so the
        // `aliases.fetch` arm takes the chase, rigor-rs#811), so the
        // class/module-alias names ride back in at export.
        let type_names: HashSet<&'static str> = self
            .known_type_names
            .iter()
            .copied()
            .chain(self.class_alias_targets.keys().copied())
            .collect();
        let (interface_method_names, interface_members) = self.flattened_interface_data();
        let project_authored_interfaces: HashSet<&'static str> = self
            .interface_project_declared
            .difference(&self.interface_non_project_declared)
            .copied()
            .collect();
        (
            self.classes,
            self.toplevel_classes,
            self.type_alias_defs,
            self.type_alias_params,
            interface_method_names,
            interface_members,
            self.qualified,
            self.short_to_qualified,
            self.object_constants,
            self.constant_types,
            type_names,
            self.synthesized_type_names,
            project_authored_interfaces,
        )
    }

    /// RBS `TypeNameResolver#resolve`-style lookup of a stored member name in
    /// ONE lexical context over the full known-type set (classes, modules,
    /// interfaces, aliases — `all_names`): innermost scope outward, then the
    /// root spelling. `Some(_)` ⇒ the name is DECLARED (no stub needed); the
    /// returned key is the resolved qualified name. Unlike the class-only
    /// [`CoreData::resolve_written_ref`], interfaces/aliases count as hits —
    /// `all_names` does not discriminate, and the missing-type scan must not
    /// stub a declared interface.
    fn resolve_type_name_rbs(&self, name: &str, ctx: &[&'static str]) -> Option<&'static str> {
        // `env.type_name?` counts `class_alias_decls` (`module_name?`) — the
        // alias check rides along every `has_type_name?`-shaped probe.
        if let Some(abs) = name.strip_prefix("::") {
            if let Some(&k) = self.known_type_names.get(abs) {
                return Some(k);
            }
            return self
                .class_alias_targets
                .get_key_value(abs)
                .map(|(k, _)| *k);
        }
        for scope in ctx.iter().rev() {
            let cand = format!("{scope}::{name}");
            if let Some(&k) = self.known_type_names.get(cand.as_str()) {
                return Some(k);
            }
            if let Some((k, _)) = self.class_alias_targets.get_key_value(cand.as_str()) {
                return Some(k);
            }
        }
        if let Some(&k) = self.known_type_names.get(name) {
            return Some(k);
        }
        self.class_alias_targets
            .get_key_value(name)
            .map(|(k, _)| *k)
    }
}

/// Parse every `*.rbs` file under `dir` (recursively) and fold its declarations
/// into `builder`. Per-file isolation (ADR-0016 never-crash): a read or parse
/// failure on one file is skipped; the rest still load. Subdirectories are
/// walked because both `core/` (e.g. `core/io/*.rbs`, `core/rubygems/*.rbs`) and
/// some stdlib libs (`stdlib/<lib>/0/<sub>/*.rbs`) nest their signatures.
/// Recursively collect every readable `*.rbs` file under `dir` into
/// `sources` — the gather half of the two-phase override ingest
/// ([`ingest_dir_into`]): every source's declarations must join
/// `known_type_names` before ANY of them ingests. Read/parse failures drop
/// only their file (ADR-0016); the parse itself happens in [`ingest_group`].
fn collect_rbs_sources(
    dir: &std::path::Path,
    sources: &mut Vec<(Option<conformance::Origin>, &'static str, bool)>,
    outside_core: &dyn Fn(&std::path::Path) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rbs_sources(&path, sources, outside_core);
        } else if path.extension().is_some_and(|e| e == "rbs") {
            if let Ok(code) = std::fs::read_to_string(&path) {
                sources.push((None, intern(&code), outside_core(&path)));
            }
        }
    }
}

/// Ingest the project's own signature files: every `signature_paths:` dir and
/// every rbs-collection gem dir, exactly as the reference's
/// `RbsLoader.project_sig_files` + `add_project_signatures` collect them —
/// `Dir.glob(dir/**/*.rbs)` per existing directory, `File.expand_path`'d into
/// a SET (a file reached twice loads once), added in SORTED order.
///
/// Issue #1510 (upstream #3967): a collection gem directory is read as rbs
/// reads a library, so files below a `_`-prefixed directory relative to the
/// gem root (`_test/`, `_scripts/`) are dropped (`RbsCollectionDiscovery.hidden_file?`).
/// A `_`-prefixed file name still loads, a `_`-prefixed component above the
/// gem root does not count, and project `signature_paths:` dirs are read whole.
/// The project's signature files (`signature_paths:` and dependency dirs) by
/// absolute path — the reference's sorted load order — and whether every
/// name was readable as UTF-8 (`false` stands the `conforms-to` scan down).
fn project_sig_files(
    sig_dirs: &[PathBuf],
    collection_dirs: &[PathBuf],
) -> (std::collections::BTreeMap<String, conformance::Phase>, bool) {
    let mut files: std::collections::BTreeMap<String, conformance::Phase> =
        std::collections::BTreeMap::new();
    // The key, printed path and stats attribution are the spelling Ruby's glob
    // gives the file. Dedup composes the whole path too: names the glob READS
    // stay raw on APFS but not on HFS+. The first occurrence's key wins.
    let mut identities: HashMap<String, String> = HashMap::new();
    let mut clean = true;
    // Issue #1122: one per-parent `read_dir` memo across every dir in the pass
    // so the shared ancestors (notably a bundle's `gems/` holding hundreds of
    // gem dirs) are listed once, not once per gem `sig/`.
    let mut roots = GlobRootCache::new();
    for (dirs, phase) in [
        (collection_dirs, conformance::Phase::Collection),
        (sig_dirs, conformance::Phase::Project),
    ] {
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let mut found = Vec::new();
            // A name the port cannot read as UTF-8: Ruby's glob sees it.
            clean &= glob_rbs(dir, &mut found);
            // Issue #159: key each file by the spelling Ruby's glob yields —
            // the directory's literal segments as the volume spells them,
            // composed — so `[sig, Sig]` loads `sig/a.rbs` ONCE, as there.
            // The `conforms-to` scan stands down on a lettered non-ASCII
            // segment (issue #1122).
            let root = ruby_glob_root_parts(dir, &mut roots);
            clean &= root.ascii_lettered && root.spelling.is_some();
            for f in found {
                if phase == conformance::Phase::Collection && hidden_collection_file(dir, &f) {
                    continue;
                }
                let keyed = match (&root.spelling, f.strip_prefix(dir).ok()) {
                    (Some(root), Some(rel)) => root.join(rel),
                    _ => f,
                };
                // A file both a `signature_paths:` dir and a collection reach
                // counts as the project's. A path that is not UTF-8 (a
                // component ABOVE the sig dir, on Linux) would be keyed and
                // re-read lossily here: stand the scan down instead.
                let keyed = expand_path(&keyed);
                let Some(keyed) = keyed.to_str() else {
                    clean = false;
                    continue;
                };
                let identity = ospath::compose(keyed).into_owned();
                if let Some(first) = identities.get(&identity) {
                    if phase == conformance::Phase::Project {
                        files.insert(first.clone(), phase);
                    }
                    continue;
                }
                identities.insert(identity, keyed.to_string());
                files.insert(keyed.to_string(), phase);
            }
        }
    }
    (files, clean)
}

/// Whether `file` sits below a `_`-prefixed directory between the collection
/// gem root `dir` and the file — the reference's
/// `RbsCollectionDiscovery.hidden_file?(root, file)` (upstream #3030 / #3967):
/// `relative.ascend.drop(1).any? { |part| part.basename.to_s.start_with?("_") }`.
/// Only directory components count (a `_foo.rbs` file name is loaded), and the
/// root itself is excluded (a `_`-prefixed root or component above it says
/// nothing about the gem's own files).
fn hidden_collection_file(dir: &std::path::Path, file: &std::path::Path) -> bool {
    let Ok(rel) = file.strip_prefix(dir) else {
        return false;
    };
    let Some(parent) = rel.parent() else {
        return false;
    };
    parent.components().any(|part| {
        matches!(part, std::path::Component::Normal(name)
            if name.to_str().is_some_and(|s| s.starts_with('_')))
    })
}

/// Issue #170 — the type-parameter count of the FIRST declaration of each
/// class and module the project's signature files declare, in load order:
/// what `generic_arity_conflict` reads off the env for a deferred file. A
/// file the parser rejects declares nothing (the reference quarantines it).
fn project_first_arities(
    sig_dirs: &[PathBuf],
    collection_dirs: &[PathBuf],
) -> HashMap<&'static str, usize> {
    let mut first = HashMap::new();
    for abs in project_sig_files(sig_dirs, collection_dirs).0.keys() {
        let Ok(code) = std::fs::read_to_string(abs) else {
            continue;
        };
        for (q, arity, _) in declared_arities(&code) {
            first.entry(q).or_insert(arity);
        }
    }
    first
}

/// Every class and module `code` declares, nested ones included, as
/// `(qualified name, type-parameter count, is a class)` in source order —
/// `RbsLoader.each_declared_class`'s walk, modules kept for the existing
/// side of the comparison (`env.class_decls` holds both). Empty when `code`
/// does not parse.
fn declared_arities(code: &str) -> Vec<(&'static str, usize, bool)> {
    fn walk<'a>(
        decls: impl Iterator<Item = Node<'a>>,
        enclosing: &[&'static str],
        out: &mut Vec<(&'static str, usize, bool)>,
    ) {
        for decl in decls {
            match decl {
                Node::Class(c) => {
                    let qual = qualified_name(enclosing, &c.name());
                    out.push((qual, c.type_params().iter().count(), true));
                    let mut inner = enclosing.to_vec();
                    inner.push(qual);
                    walk(c.members().iter(), &inner, out);
                }
                Node::Module(m) => {
                    let qual = qualified_name(enclosing, &m.name());
                    out.push((qual, m.type_params().iter().count(), false));
                    let mut inner = enclosing.to_vec();
                    inner.push(qual);
                    walk(m.members().iter(), &inner, out);
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    if let Ok(sig) = parse(code) {
        walk(sig.declarations().iter(), &[], &mut out);
    }
    out
}

/// One parsed project/collection signature file, held between the parse pass
/// and the deferred ingest so the iterative `use` quarantine can drop it
/// before anything is ingested.
struct ProjectFile {
    abs: String,
    abs_key: &'static str,
    phase: conformance::Phase,
    code: &'static str,
    sig: SignatureNode<'static>,
    /// Qualified type names this file declares (class/module/interface/type
    /// alias), the `known_type_names` contribution.
    names: Vec<&'static str>,
    /// Class/module aliases this file declares: `(qualified new name, old
    /// name as written, lexical context)`.
    aliases: Vec<(&'static str, &'static str, Vec<&'static str>)>,
}

/// The reference's `COLLISION_QUARANTINE_NOTE`.
const COLLISION_QUARANTINE_NOTE: &str =
    "duplicated declaration against bundled RBS — quarantined so the rest of the RBS env still loads";

fn ingest_project_dirs(
    builder: &mut Builder,
    sig_dirs: &[PathBuf],
    collection_dirs: &[PathBuf],
    quarantine_uses: bool,
) {
    let (files, clean) = project_sig_files(sig_dirs, collection_dirs);
    if !clean {
        builder.conformance.block();
        builder.quarantine_incomplete = true;
    }
    // The prefixes `RunStats.partition_classes` tests, `/`-terminated.
    let prefixes: Vec<String> = collection_dirs
        .iter()
        .chain(sig_dirs)
        .filter_map(|d| expand_path(d).to_str().map(|s| format!("{}/", s.trim_end_matches('/'))))
        .collect();
    // Issue #168 — the project load runs in the reference's order:
    //
    //   1. PARSE every file and collect every declared name FIRST. RBS loads
    //      all project declarations into the env (and the `UseMap::Table`
    //      children snapshot) before resolving any of them, so `use Foo::*`
    //      sees a decl in ANY project file, not just files ingested so far.
    //   2. RESOLVE + ingest each file under its own per-file context
    //      (`use` map, `resolve-type-names: false`) — source-local, exactly
    //      like `Environment#resolve_type_names` iterating sources.
    //
    // Upstream #3837 inserts a prepare fixpoint between them: a project file
    // whose wildcard `use` names no declared namespace is unloaded whole,
    // iteratively, because unloading a file can orphan a reader of its
    // namespace (`use Alpha::*` where `Alpha` lived only in the dropped
    // file). The surviving files' names are applied to `builder` only after
    // the fixpoint, so a quarantined file's declarations never enter the
    // resolver.
    let mut parsed_files: Vec<ProjectFile> = Vec::new();
    // rigor-rs#1381 / #1388 finding 3: the reference adds project signatures
    // file-by-file in sorted order and, on `RBS::DuplicatedDeclarationError`
    // from `Environment#insert_rbs_decl`, drops that whole file
    // (`RbsLoader#add_project_parsed_decls`). Four separate tables, same as
    // RBS — a type alias does not collide with a class, an interface does not
    // collide with a class. A same-kind class or module is a reopen (the file
    // loads; inner decls still collide). `add_source` inserts every decl
    // before the raise; those names do not survive `resolve_type_names`, but
    // a later file still collides with them. On a hit, keep `pending` (names
    // inserted before the raise only) and skip the file: no
    // `collect_project_decl_names`, no ingest. Method redeclarations are
    // `DuplicatedMethodDefinitionError` at definition build, not this gate.
    //
    // Oracle on the pin: `a.rbs` `LIMIT: Integer` then `b.rbs` the same plus
    // `module App; type id = Integer` drops `b.rbs`, so `c.rbs`'s
    // `App::id = String` is the alias that loads.
    let mut seen = seed_decl_tables(builder);
    for (abs, phase) in files {
        let Ok(code) = std::fs::read_to_string(&abs) else {
            // A directory named `*.rbs` or a dangling link is skipped upstream
            // too; a real file the port cannot read (not UTF-8) is one it
            // cannot prove it reads as the reference does.
            if std::fs::metadata(&abs).is_ok_and(|m| m.is_file()) {
                builder.conformance.block();
            }
            // The quarantine row needs the full list: an unreadable entry
            // could be a parse-quarantined file in the reference.
            builder.quarantine_incomplete = true;
            continue;
        };
        // A NUL byte crashes the reference's run; `resolve-type-names` is a
        // magic comment rbs reads Ruby-side (the port's parser never sees it).
        if code.contains('\0') || code.contains("resolve-type-names") {
            builder.conformance.block();
            builder.quarantine_incomplete = true;
        }
        // Interned so the parsed `SignatureNode<'static>` can travel alongside
        // the text into the deferred pass-2 ingest.
        let code: &'static str = intern(&code);
        let abs_key = intern(&abs);
        match parse(code) {
            Ok(sig) => {
                let mut pending = DeclTables::default();
                let collides =
                    file_insert_collides(sig.declarations().iter(), &[], &seen, &mut pending);
                // Names inserted before the raise stay in the pre-resolve
                // tables. The colliding decl and everything after it are not
                // in `pending` (`file_insert_collides` returns at the raise).
                seen.constants.extend(pending.constants);
                seen.type_aliases.extend(pending.type_aliases);
                seen.interfaces.extend(pending.interfaces);
                seen.globals.extend(pending.globals);
                if collides {
                    builder.collision_quarantined.insert(
                        abs_key,
                        format!("{abs}: {COLLISION_QUARANTINE_NOTE}"),
                    );
                    continue;
                }
                // Collect the declaration names per file; they join
                // `builder.known_type_names` only after the `use` quarantine
                // fixpoint, so a quarantined file contributes nothing.
                let mut names = Vec::new();
                let mut aliases = Vec::new();
                collect_decl_names_into(
                    sig.declarations().iter(),
                    &[],
                    &mut names,
                    &mut aliases,
                );
                parsed_files.push(ProjectFile {
                    abs,
                    abs_key,
                    phase,
                    code,
                    sig,
                    names,
                    aliases,
                });
            }
            Err(e) => {
                // A file the parser rejects is never dropped silently — the
                // same rule the ingest loop below applies, raised early here
                // because this file never reaches it.
                builder.conformance.block();
                builder.parse_quarantined.insert(
                    abs_key,
                    format!("{abs}: {}", e.lines().next().unwrap_or("").trim()),
                );
            }
        }
    }

    // Upstream #3837 `UnresolvableUseClauses.prepare`: iteratively unload every
    // project/collection file holding a wildcard `use` whose namespace no
    // declaration lives under, recomputing the known-type namespace table
    // after each pass so a newly orphaned reader is dropped too.
    let mut use_quarantined = false;
    if quarantine_uses {
        let base_names: HashSet<&'static str> = builder.known_type_names.clone();
        let base_aliases: HashSet<&'static str> =
            builder.class_alias_targets.keys().copied().collect();
        loop {
            let mut names = base_names.clone();
            let mut alias_keys = base_aliases.clone();
            for file in &parsed_files {
                names.extend(file.names.iter().copied());
                alias_keys.extend(file.aliases.iter().map(|(new_name, _, _)| *new_name));
            }
            let children = use_map_children_from(names.iter().copied(), alias_keys.iter().copied());
            let mut culprits: Vec<(usize, &'static str, String)> = Vec::new();
            for (index, file) in parsed_files.iter().enumerate() {
                let unresolvable = unresolvable_use_namespaces(&file.sig, &children);
                if unresolvable.is_empty() {
                    continue;
                }
                let clauses = unresolvable
                    .iter()
                    .map(|namespace| format!("{namespace}::*"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let note = format!(
                    "{}: use {} names a namespace no declaration lives under; RBS cannot resolve it, so the file is quarantined whole",
                    file.abs, clauses
                );
                culprits.push((index, file.abs_key, note));
            }
            if culprits.is_empty() {
                break;
            }
            use_quarantined = true;
            for (_, key, note) in &culprits {
                builder.collision_quarantined.insert(key, note.clone());
            }
            for (index, _, _) in culprits.into_iter().rev() {
                parsed_files.remove(index);
            }
        }
    }
    if use_quarantined {
        // The old `bad_wildcard` path stood the `conforms-to` scan down; a
        // quarantined file is no longer walked, so keep it blocked here.
        builder.conformance.block();
    }
    // Every surviving declaration name joins `known_type_names` — the set
    // `use Foo::*` expands against (and the missing-type scan's declared set)
    // — before any file resolves. `ingest_sig` re-records them on the real
    // ingest path; the pre-pass exists because the wildcard children table is
    // computed BEFORE the first file folds in.
    for file in &parsed_files {
        for &name in &file.names {
            builder.known_type_names.insert(name);
        }
        for (new_name, old_name, ctx) in &file.aliases {
            builder
                .class_alias_targets
                .entry(*new_name)
                .or_insert_with(|| (*old_name, ctx.clone()));
        }
    }

    // `UseMap::Table#compute_children` — `Foo` → the leaf→child map of every
    // known type DIRECTLY under `Foo` — over the whole known set (bundled +
    // surviving project), computed once before any file resolves.
    let children = use_map_children(builder);

    // Pass 2: ingest each surviving file under its per-file resolution context.
    for file in parsed_files {
        let ProjectFile { abs, abs_key: key, phase, code, sig, .. } = file;
        let origin = match phase {
            conformance::Phase::Collection => conformance::Origin::Collection(key),
            conformance::Phase::Project => conformance::Origin::Project(key),
        };
        builder.conformance.set_origin(Some(origin));
        builder.decl_source_outside_core = true;
        let walked = builder.conformance.walks();
        // `RunStats.partition_classes`: `File.absolute_path(file)` starts
        // with `File.absolute_path(path) + "/"` for some loaded signature
        // path, as SPELLED. Only a file outside every one (a spelling the
        // glob rewrote) pays for the key snapshot.
        let unattributed = (!prefixes.iter().any(|p| abs.starts_with(p.as_str())))
            .then(|| builder.qualified.keys().copied().collect::<HashSet<_>>());
        let ctx = file_sig_ctx(&sig, code, &children);
        if ctx.bad_wildcard {
            // Backstop for a wildcard `use` the prepare pass did not drop:
            // the reference's `children.fetch` raises `KeyError` and the run
            // dies with an internal-analyzer-error row — a crash shape the
            // port cannot reproduce (its message embeds a Ruby object
            // address) and must not approximate with its own findings.
            builder.conformance.block();
        }
        builder.ingest_sig(code, &sig, Some(&ctx));
        builder.decl_source_outside_core = false;
        if let Some(before) = unattributed {
            let new: Vec<&'static str> =
                builder.qualified.keys().copied().filter(|k| !before.contains(k)).collect();
            builder.stats_unattributed_classes.extend(new);
        }
        // Not walked = the port's parser rejected it: never drop it silently.
        if builder.conformance.walks() == walked {
            builder.conformance.block();
        }
        builder.conformance.set_origin(None);
    }
}

/// The wildcard `use` namespaces in `sig` that have no known type under them
/// — the reference's `UnresolvableUseClauses.unresolvable_clause?`. Each
/// returned name is the namespace without its leading `::` (matching
/// [`use_map_children_from`]'s keys), in directive order, deduplicated.
fn unresolvable_use_namespaces(
    sig: &SignatureNode<'_>,
    children: &HashMap<&'static str, Vec<&'static str>>,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    for directive in sig.directives().iter() {
        let Node::Use(use_) = directive else {
            continue;
        };
        for clause in use_.clauses().iter() {
            let Node::UseWildcardClause(wc) = clause else {
                continue;
            };
            let Some(namespace) = namespace_path_str(&wc.namespace()) else {
                continue;
            };
            if !children.contains_key(namespace) && !out.contains(&namespace) {
                out.push(namespace);
            }
        }
    }
    out
}

/// Constant-namespace kind for the project-sig quarantine pre-pass.
/// Class alias and module alias share one kind: `insert_rbs_decl` treats
/// both as a `constant_entry` hit for every incoming constant-namespace decl.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstNsKind {
    Class,
    Module,
    Constant,
    Alias,
}

/// The four `Environment#insert_rbs_decl` tables. Not merged: a type alias
/// does not collide with a class of the same spelling, and an interface does
/// not collide with a class.
#[derive(Default)]
struct DeclTables {
    constants: HashMap<&'static str, ConstNsKind>,
    type_aliases: HashSet<&'static str>,
    interfaces: HashSet<&'static str>,
    globals: HashSet<&'static str>,
}

/// Seed from what bundled + plugin ingest already wrote. Class/module entries
/// overwrite a constant or alias of the same name, matching `constant_entry`
/// (class_decls, then aliases, then constants). `interface_raw` also stores
/// the leaf of a nested interface (`Hash::_Pair` → `_Pair`); that leaf is not
/// an `interface_decls` key, and `known_type_names` holds the qualified decl
/// name only.
fn seed_decl_tables(builder: &Builder) -> DeclTables {
    let mut constants = HashMap::new();
    for &name in builder.constant_types.keys() {
        constants.insert(name, ConstNsKind::Constant);
    }
    for &name in builder.class_alias_targets.keys() {
        constants.insert(name, ConstNsKind::Alias);
    }
    for (&name, entry) in &builder.qualified {
        constants.insert(
            name,
            if entry.is_module {
                ConstNsKind::Module
            } else {
                ConstNsKind::Class
            },
        );
    }
    let interfaces = builder
        .interface_raw
        .keys()
        .copied()
        .filter(|name| builder.known_type_names.contains(name))
        .collect();
    DeclTables {
        constants,
        type_aliases: builder.type_alias_defs.keys().copied().collect(),
        interfaces,
        globals: builder.global_names.iter().copied().collect(),
    }
}

/// `true` when `incoming` would raise `DuplicatedDeclarationError` against
/// `existing`. A same-kind class or module is a reopen, not a collision.
fn const_namespace_collision(existing: Option<ConstNsKind>, incoming: ConstNsKind) -> bool {
    let Some(existing) = existing else {
        return false;
    };
    !matches!(
        (existing, incoming),
        (ConstNsKind::Class, ConstNsKind::Class) | (ConstNsKind::Module, ConstNsKind::Module)
    )
}

/// Record `name` as `kind` in the constant namespace, or report a collision
/// (already accepted, or a second declaration in this file). A reopen does
/// not rewrite the stored kind.
fn observe_const(
    seeded: &DeclTables,
    pending: &mut DeclTables,
    name: &'static str,
    kind: ConstNsKind,
) -> bool {
    let existing = pending
        .constants
        .get(name)
        .copied()
        .or_else(|| seeded.constants.get(name).copied());
    if const_namespace_collision(existing, kind) {
        return true;
    }
    if existing.is_none() {
        pending.constants.insert(name, kind);
    }
    false
}

/// Record `name` in a non-constant table, or report a collision. Intra-file
/// duplicates drop the file, same as the alias gate's `local` set.
fn observe_unique(
    seeded: &HashSet<&'static str>,
    pending: &mut HashSet<&'static str>,
    name: &'static str,
) -> bool {
    seeded.contains(name) || !pending.insert(name)
}

/// Whether inserting `decls` would raise `DuplicatedDeclarationError`.
/// A collision anywhere drops the whole file; names already noted in
/// `pending` are discarded by the caller. Keys are [`qualified_name`]
/// (an absolute decl name is rooted). Globals are keyed by their own name,
/// not the enclosing class. Methods are not declarations of this error.
fn file_insert_collides<'a>(
    decls: impl Iterator<Item = Node<'a>>,
    enclosing: &[&'static str],
    seeded: &DeclTables,
    pending: &mut DeclTables,
) -> bool {
    for decl in decls {
        match decl {
            Node::Class(c) => {
                let qual = qualified_name(enclosing, &c.name());
                if observe_const(seeded, pending, qual, ConstNsKind::Class) {
                    return true;
                }
                let mut inner = enclosing.to_vec();
                inner.push(qual);
                if file_insert_collides(c.members().iter(), &inner, seeded, pending) {
                    return true;
                }
            }
            Node::Module(m) => {
                let qual = qualified_name(enclosing, &m.name());
                if observe_const(seeded, pending, qual, ConstNsKind::Module) {
                    return true;
                }
                let mut inner = enclosing.to_vec();
                inner.push(qual);
                if file_insert_collides(m.members().iter(), &inner, seeded, pending) {
                    return true;
                }
            }
            Node::Constant(c) => {
                if observe_const(
                    seeded,
                    pending,
                    qualified_name(enclosing, &c.name()),
                    ConstNsKind::Constant,
                ) {
                    return true;
                }
            }
            Node::ClassAlias(ca) => {
                if observe_const(
                    seeded,
                    pending,
                    qualified_name(enclosing, &ca.new_name()),
                    ConstNsKind::Alias,
                ) {
                    return true;
                }
            }
            Node::ModuleAlias(ma) => {
                if observe_const(
                    seeded,
                    pending,
                    qualified_name(enclosing, &ma.new_name()),
                    ConstNsKind::Alias,
                ) {
                    return true;
                }
            }
            Node::TypeAlias(ta) => {
                if observe_unique(
                    &seeded.type_aliases,
                    &mut pending.type_aliases,
                    qualified_name(enclosing, &ta.name()),
                ) {
                    return true;
                }
            }
            Node::Interface(i) => {
                if observe_unique(
                    &seeded.interfaces,
                    &mut pending.interfaces,
                    qualified_name(enclosing, &i.name()),
                ) {
                    return true;
                }
            }
            Node::Global(g) => {
                if observe_unique(
                    &seeded.globals,
                    &mut pending.globals,
                    intern(g.name().as_str()),
                ) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Collect the qualified name of every declaration in `decls` (nested members
/// included) into `names`, and every class/module alias into `aliases` — the
/// project-name pre-pass the `use Foo::*` expansion table needs before any
/// file resolves, held per file so a quarantined file's names never enter the
/// shared builder.
fn collect_decl_names_into<'a>(
    decls: impl Iterator<Item = Node<'a>>,
    enclosing: &[&'static str],
    names: &mut Vec<&'static str>,
    aliases: &mut Vec<(&'static str, &'static str, Vec<&'static str>)>,
) {
    for decl in decls {
        match decl {
            Node::Class(c) => {
                let qual = qualified_name(enclosing, &c.name());
                names.push(qual);
                let mut inner = enclosing.to_vec();
                inner.push(qual);
                collect_decl_names_into(c.members().iter(), &inner, names, aliases);
            }
            Node::Module(m) => {
                let qual = qualified_name(enclosing, &m.name());
                names.push(qual);
                let mut inner = enclosing.to_vec();
                inner.push(qual);
                collect_decl_names_into(m.members().iter(), &inner, names, aliases);
            }
            Node::Interface(i) => {
                names.push(qualified_name(enclosing, &i.name()));
            }
            Node::TypeAlias(ta) => {
                names.push(qualified_name(enclosing, &ta.name()));
            }
            Node::ClassAlias(ca) => {
                let qual = qualified_name(enclosing, &ca.new_name());
                if let Some(old) = written_ref(&ca.old_name()) {
                    aliases.push((qual, old, enclosing.to_vec()));
                }
            }
            Node::ModuleAlias(ma) => {
                let qual = qualified_name(enclosing, &ma.new_name());
                if let Some(old) = written_ref(&ma.old_name()) {
                    aliases.push((qual, old, enclosing.to_vec()));
                }
            }
            _ => {}
        }
    }
}

/// Record every declaration name and class/module alias in `decls` into
/// `builder` — the bundled/plugin two-phase ingest pre-pass.
fn collect_decl_names_into_builder<'a>(
    decls: ruby_rbs::node::NodeList<'a>,
    builder: &mut Builder,
) {
    let mut names = Vec::new();
    let mut aliases = Vec::new();
    collect_decl_names_into(decls.iter(), &[], &mut names, &mut aliases);
    for name in names {
        builder.known_type_names.insert(name);
    }
    for (new_name, old_name, ctx) in aliases {
        builder
            .class_alias_targets
            .entry(new_name)
            .or_insert_with(|| (old_name, ctx));
    }
}

/// `UseMap::Table#compute_children` over the builder's known-type set —
/// `namespace` → the qualified names directly beneath it (`"Foo"` →
/// `["Foo::Bar", "Foo::Impl"]`, one `::` level deep only), which a
/// `use Foo::*` clause expands through.
fn use_map_children(builder: &Builder) -> HashMap<&'static str, Vec<&'static str>> {
    use_map_children_from(
        builder.known_type_names.iter().copied(),
        builder.class_alias_targets.keys().copied(),
    )
}

/// [`use_map_children`] over explicit name sets — used by the iterative `use`
/// quarantine, which recomputes the table over the surviving files only.
fn use_map_children_from(
    names: impl IntoIterator<Item = &'static str>,
    alias_keys: impl IntoIterator<Item = &'static str>,
) -> HashMap<&'static str, Vec<&'static str>> {
    let mut children: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
    // `Table#known_types` merges `class_alias_decls` too — a `use Lib::*`
    // maps `Al` ⇒ `Lib::Al` when `Lib::Al` is an alias (rigor-rs#811).
    for name in names.into_iter().chain(alias_keys) {
        if let Some(pos) = name.rfind("::") {
            children.entry(&name[..pos]).or_default().push(name);
        }
    }
    for list in children.values_mut() {
        list.sort_unstable();
    }
    children
}

/// Issue #168 (`collect_type_references` over `MethodType#each_type`): every
/// name-bearing type reachable inside `node`, stored the way
/// `resolve_type_names` left it (`use`-mapped / `::`-anchored / root-only via
/// [`member_name`]). Only `ClassInstance` / `Interface` / `Alias` names are
/// candidates (the three kinds `VarianceCalculator#type` raises for); every
/// other node is traversed for the types nested inside it.
fn collect_method_type_names(
    mt: &ruby_rbs::node::MethodTypeNode,
    ctx: Option<&FileSigCtx>,
    out: &mut Vec<&'static str>,
) {
    collect_type_node_names(&mt.type_(), ctx, out);
    if let Some(b) = mt.block() {
        collect_type_node_names(&b.type_(), ctx, out);
        if let Some(st) = b.self_type() {
            collect_type_node_names(&st, ctx, out);
        }
    }
}

fn collect_type_node_names(node: &Node, ctx: Option<&FileSigCtx>, out: &mut Vec<&'static str>) {
    match node {
        Node::ClassInstanceType(ci) => {
            if let Some(n) = member_name(ctx, &ci.name()) {
                out.push(n);
            }
            for a in ci.args().iter() {
                collect_type_node_names(&a, ctx, out);
            }
        }
        Node::InterfaceType(i) => {
            if let Some(n) = member_name(ctx, &i.name()) {
                out.push(n);
            }
            for a in i.args().iter() {
                collect_type_node_names(&a, ctx, out);
            }
        }
        Node::AliasType(a) => {
            if let Some(n) = member_name(ctx, &a.name()) {
                out.push(n);
            }
            for arg in a.args().iter() {
                collect_type_node_names(&arg, ctx, out);
            }
        }
        Node::UnionType(u) => {
            for t in u.types().iter() {
                collect_type_node_names(&t, ctx, out);
            }
        }
        Node::IntersectionType(u) => {
            for t in u.types().iter() {
                collect_type_node_names(&t, ctx, out);
            }
        }
        Node::OptionalType(o) => collect_type_node_names(&o.type_(), ctx, out),
        Node::TupleType(t) => {
            for e in t.types().iter() {
                collect_type_node_names(&e, ctx, out);
            }
        }
        Node::RecordType(r) => {
            for (_k, f) in r.all_fields().iter() {
                match f {
                    Node::RecordFieldType(rf) => collect_type_node_names(&rf.type_(), ctx, out),
                    other => collect_type_node_names(&other, ctx, out),
                }
            }
        }
        Node::ProcType(p) => {
            collect_type_node_names(&p.type_(), ctx, out);
            if let Some(b) = p.block() {
                collect_type_node_names(&b.type_(), ctx, out);
                if let Some(st) = b.self_type() {
                    collect_type_node_names(&st, ctx, out);
                }
            }
            if let Some(st) = p.self_type() {
                collect_type_node_names(&st, ctx, out);
            }
        }
        Node::FunctionType(ft) => collect_function_type_names(ft, ctx, out),
        Node::MethodType(mt) => collect_method_type_names(mt, ctx, out),
        Node::BlockType(b) => {
            collect_type_node_names(&b.type_(), ctx, out);
            if let Some(st) = b.self_type() {
                collect_type_node_names(&st, ctx, out);
            }
        }
        _ => {}
    }
}

fn collect_function_type_names(
    ft: &ruby_rbs::node::FunctionTypeNode,
    ctx: Option<&FileSigCtx>,
    out: &mut Vec<&'static str>,
) {
    for p in ft
        .required_positionals()
        .iter()
        .chain(ft.optional_positionals().iter())
        .chain(ft.trailing_positionals().iter())
    {
        match p {
            Node::FunctionParam(fp) => collect_type_node_names(&fp.type_(), ctx, out),
            other => collect_type_node_names(&other, ctx, out),
        }
    }
    for p in [
        ft.rest_positionals(),
        ft.rest_keywords(),
    ]
    .into_iter()
    .flatten()
    {
        match p {
            Node::FunctionParam(fp) => collect_type_node_names(&fp.type_(), ctx, out),
            other => collect_type_node_names(&other, ctx, out),
        }
    }
    for (_k, v) in ft
        .required_keywords()
        .iter()
        .chain(ft.optional_keywords().iter())
    {
        match v {
            Node::FunctionParam(fp) => collect_type_node_names(&fp.type_(), ctx, out),
            other => collect_type_node_names(&other, ctx, out),
        }
    }
    collect_type_node_names(&ft.return_type(), ctx, out);
}

/// rigor-rs#1320: one name-bearing type node with its source byte range.
#[derive(Clone, Copy)]
struct TypeNodeRef {
    name: &'static str,
    start: i32,
    end: i32,
}


fn collect_method_type_refs(
    mt: &ruby_rbs::node::MethodTypeNode,
    ctx: Option<&FileSigCtx>,
    out: &mut Vec<TypeNodeRef>,
) {
    walk_method_type_refs(mt, ctx, &mut |name, start, end| {
        out.push(TypeNodeRef { name, start, end });
    });
}


fn collect_type_node_refs(node: &Node, ctx: Option<&FileSigCtx>, out: &mut Vec<TypeNodeRef>) {
    walk_type_node_refs(node, ctx, &mut |name, start, end| {
        out.push(TypeNodeRef { name, start, end });
    });
}

fn walk_method_type_refs(
    mt: &ruby_rbs::node::MethodTypeNode,
    ctx: Option<&FileSigCtx>,
    f: &mut dyn FnMut(&'static str, i32, i32),
) {
    walk_type_node_refs(&mt.type_(), ctx, f);
    if let Some(b) = mt.block() {
        walk_type_node_refs(&b.type_(), ctx, f);
        if let Some(st) = b.self_type() {
            walk_type_node_refs(&st, ctx, f);
        }
    }
}

fn walk_type_node_refs(
    node: &Node,
    ctx: Option<&FileSigCtx>,
    f: &mut dyn FnMut(&'static str, i32, i32),
) {
    let loc = node.location();
    let (start, end) = (loc.start(), loc.end());
    match node {
        Node::ClassInstanceType(ci) => {
            if let Some(n) = member_name(ctx, &ci.name()) {
                f(n, start, end);
            }
            for a in ci.args().iter() {
                walk_type_node_refs(&a, ctx, f);
            }
        }
        Node::InterfaceType(i) => {
            if let Some(n) = member_name(ctx, &i.name()) {
                f(n, start, end);
            }
            for a in i.args().iter() {
                walk_type_node_refs(&a, ctx, f);
            }
        }
        Node::AliasType(a) => {
            if let Some(n) = member_name(ctx, &a.name()) {
                f(n, start, end);
            }
            for arg in a.args().iter() {
                walk_type_node_refs(&arg, ctx, f);
            }
        }
        Node::UnionType(u) => {
            for t in u.types().iter() {
                walk_type_node_refs(&t, ctx, f);
            }
        }
        Node::IntersectionType(u) => {
            for t in u.types().iter() {
                walk_type_node_refs(&t, ctx, f);
            }
        }
        Node::OptionalType(o) => walk_type_node_refs(&o.type_(), ctx, f),
        Node::TupleType(t) => {
            for e in t.types().iter() {
                walk_type_node_refs(&e, ctx, f);
            }
        }
        Node::RecordType(r) => {
            for (_k, field) in r.all_fields().iter() {
                match field {
                    Node::RecordFieldType(rf) => walk_type_node_refs(&rf.type_(), ctx, f),
                    other => walk_type_node_refs(&other, ctx, f),
                }
            }
        }
        Node::ProcType(p) => {
            walk_type_node_refs(&p.type_(), ctx, f);
            if let Some(b) = p.block() {
                walk_type_node_refs(&b.type_(), ctx, f);
                if let Some(st) = b.self_type() {
                    walk_type_node_refs(&st, ctx, f);
                }
            }
            if let Some(st) = p.self_type() {
                walk_type_node_refs(&st, ctx, f);
            }
        }
        Node::FunctionType(ft) => walk_function_type_refs(ft, ctx, f),
        Node::MethodType(mt) => walk_method_type_refs(mt, ctx, f),
        Node::BlockType(b) => {
            walk_type_node_refs(&b.type_(), ctx, f);
            if let Some(st) = b.self_type() {
                walk_type_node_refs(&st, ctx, f);
            }
        }
        _ => {}
    }
}

fn walk_function_type_refs(
    ft: &ruby_rbs::node::FunctionTypeNode,
    ctx: Option<&FileSigCtx>,
    f: &mut dyn FnMut(&'static str, i32, i32),
) {
    for p in ft
        .required_positionals()
        .iter()
        .chain(ft.optional_positionals().iter())
        .chain(ft.trailing_positionals().iter())
    {
        match p {
            Node::FunctionParam(fp) => walk_type_node_refs(&fp.type_(), ctx, f),
            other => walk_type_node_refs(&other, ctx, f),
        }
    }
    for p in [
        ft.rest_positionals(),
        ft.rest_keywords(),
    ]
    .into_iter()
    .flatten()
    {
        match p {
            Node::FunctionParam(fp) => walk_type_node_refs(&fp.type_(), ctx, f),
            other => walk_type_node_refs(&other, ctx, f),
        }
    }
    for (_k, v) in ft
        .required_keywords()
        .iter()
        .chain(ft.optional_keywords().iter())
    {
        match v {
            Node::FunctionParam(fp) => walk_type_node_refs(&fp.type_(), ctx, f),
            other => walk_type_node_refs(&other, ctx, f),
        }
    }
    walk_type_node_refs(&ft.return_type(), ctx, f);
}

/// rigor-rs#1320: the reference's `RBS::Location#to_s` for a type node's byte
/// range — `file:start_line:start_col...end_line:end_col` with 1-based lines
/// and 0-based character columns (RBS `Buffer#pos_to_loc`).
fn rbs_location_string(file: &str, code: &str, start: i32, end: i32) -> String {
    let to_byte = |pos: i32| usize::try_from(pos).unwrap_or(0).min(code.len());
    let pos = |byte: usize| -> (usize, usize) {
        let mut line = 1usize;
        let mut col = 0usize;
        for (idx, ch) in code.char_indices() {
            if idx >= byte {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        (line, col)
    };
    let (sl, sc) = pos(to_byte(start));
    let (el, ec) = pos(to_byte(end));
    format!("{file}:{sl}:{sc}...{el}:{ec}")
}

/// Issue #168 (`synthesize_missing_namespaces` in the reference): a project
/// decl `class Foo::Bar` whose enclosing `Foo` was never declared makes
/// `DefinitionBuilder#build_instance` raise `NoTypeFoundError` there — the
/// reference synthesizes an empty `module Foo` so the classes still build.
/// Every proper `::` prefix of every qualified class/module key must itself
/// be a qualified (class/module) decl; a missing one gets an empty module
/// stub. Runs BEFORE the referenced-type stub pass, as the reference orders
/// them — the stubs it lands are then "already declared" there.
fn synthesize_missing_namespaces(builder: &mut Builder) {
    let mut missing: Vec<&str> = Vec::new();
    for name in builder.qualified.keys() {
        let mut idx = name.len();
        while let Some(pos) = name[..idx].rfind("::") {
            let prefix = &name[..pos];
            if !builder.qualified.contains_key(prefix) && !missing.contains(&prefix) {
                missing.push(prefix);
            }
            idx = pos;
        }
    }
    // Shallowest-first, matching the reference's depth sort — a nested stub's
    // own prefix is synthesized by the time it lands.
    missing.sort_by_key(|n| n.matches("::").count());
    for prefix in missing {
        let key = intern(prefix);
        let entry = ClassEntry {
            is_module: true,
            ..Default::default()
        };
        builder.merge_qualified(key, entry.clone());
        let leaf = key.rsplit("::").next().unwrap_or(key);
        builder.short_to_qualified_push(leaf, key);
        builder.merge(leaf, entry, false);
        builder.known_type_names.insert(key);
        builder.synthesized_type_names.insert(key);
    }
}

/// Issue #168 (`stub_missing_referenced_types` in the reference): find the
/// type names PROJECT declarations reference but no declaration provides, and
/// synthesize the same empty declarations the reference appends — namespaces
/// as `module`, `_x` as `interface`, lowercase as `type x = untyped`,
/// everything else as `class` — iterating to a fixpoint because a fresh stub
/// can itself resolve a name the previous pass could not. `project_qualified`
/// is the class/module-keyed provenance set — the scan is bounded to
/// project-declared entries exactly like `project_entry?` bounds the
/// reference's walk.
fn synthesize_missing_referenced_types(
    builder: &mut Builder,
    project_qualified: &HashSet<&'static str>,
) {
    // The reference's `synthesize_missing_namespaces` runs FIRST: enclosing
    // namespaces of declared qualified names get `module` stubs before any
    // member-level reference is considered.
    synthesize_missing_namespaces(builder);

    let mut previous: Option<BTreeSet<String>> = None;
    for _ in 0..5 {
        // `unresolved_referenced_types`: the references no declaration
        // provides, per project-declared qualified entry.
        let mut missing: BTreeSet<String> = BTreeSet::new();
        for &q in project_qualified {
            let Some(entry) = builder.qualified.get(q) else {
                continue;
            };
            for &name in &entry.referenced_type_names {
                // `declared_reference?` — `env.type_name?(normalize(name))`.
                // Resolves in EVERY recorded member context (a name declared
                // under any of the entry's decl scopes is declared — `any`
                // keeps the stub set a strict subset of the reference's, so
                // the pass never over-synthesizes); failing that, the
                // reference falls back to the name `absolute!`'d at the root.
                let resolved = entry
                    .member_ctxs
                    .iter()
                    .any(|ctx| builder.resolve_type_name_rbs(name, ctx).is_some());
                if resolved {
                    continue;
                }
                let cand = name.strip_prefix("::").unwrap_or(name);
                // `env.type_name?(::cand)` — `class_alias_decls` count too.
                if !builder.known_type_names.contains(cand)
                    && !builder.class_alias_targets.contains_key(cand)
                {
                    missing.insert(cand.to_string());
                }
            }
        }
        if missing.is_empty() || previous.as_ref() == Some(&missing) {
            break;
        }
        // `append_stub_declarations`: enclosing `::` prefixes of a missing
        // name are stubbed with it, minus anything already declared.
        let mut names = missing.clone();
        for m in &missing {
            let mut idx = m.len();
            while let Some(pos) = m[..idx].rfind("::") {
                names.insert(m[..pos].to_string());
                idx = pos;
            }
        }
        names.retain(|n| {
            !builder.known_type_names.contains(n.as_str())
                && !builder.class_alias_targets.contains_key(n.as_str())
        });
        if names.is_empty() {
            break;
        }
        let mut synthesized = false;
        for name in &names {
            synthesized |= synthesize_stub(builder, name, &names);
        }
        if !synthesized {
            break;
        }
        previous = Some(missing);
    }
}

/// `stub_declaration_for`: the declaration kind a stubbed name's leaf syntax
/// requires — `module` for a name another stub nests under, `interface` for a
/// `_`-leaf, `type x = untyped` for a lowercase leaf, `class` otherwise.
/// `names` is the whole stub set (for the namespace check). Returns whether a
/// stub landed.
///
/// Only the `module` / `class` arms join `synthesized_type_names` — exactly
/// the reference's `names_synthesized_in` (class/module `class_decls` only):
/// the `interface` and `type` stubs read as `untyped` through every consumer
/// anyway (`RbsTypeTranslator` maps an interface to `Dynamic[Top]`).
fn synthesize_stub(builder: &mut Builder, name: &str, names: &BTreeSet<String>) -> bool {
    let is_namespace = names
        .iter()
        .any(|other| other != name && other.starts_with(&format!("{name}::")));
    let leaf = name.rsplit("::").next().unwrap_or(name);
    if is_namespace {
        let key = intern(name);
        let entry = ClassEntry {
            is_module: true,
            ..Default::default()
        };
        builder.merge_qualified(key, entry.clone());
        let leaf = key.rsplit("::").next().unwrap_or(key);
        builder.short_to_qualified_push(leaf, key);
        builder.merge(leaf, entry, false);
        builder.known_type_names.insert(key);
        builder.synthesized_type_names.insert(key);
        true
    } else if leaf.starts_with('_') {
        // The `interface` stub — a methodless interface the
        // `qualified_self_type_provides` walk must know exists-but-is-empty
        // (it answers "provides nothing" rather than "unknown ⇒ assume
        // provided"). Not a class decl ⇒ stays out of `synthesized_type_names`.
        builder.interface_raw.entry(intern(leaf)).or_default();
        builder.known_type_names.insert(intern(name));
        true
    } else if leaf.chars().next().is_some_and(|c| c.is_lowercase()) {
        // `type x = untyped` — the acceptance walk treats `Other` as
        // admit-everything, matching the `Dynamic[Top]` an invented alias
        // reads as in the reference.
        builder
            .type_alias_defs
            .entry(intern(leaf))
            .or_insert_with(|| RetainedParamType::Other("untyped".to_string()));
        builder.known_type_names.insert(intern(name));
        true
    } else {
        let key = intern(name);
        builder.merge_qualified(key, ClassEntry::default());
        builder.known_type_names.insert(key);
        builder.synthesized_type_names.insert(key);
        true
    }
}

/// Ruby's `Dir.glob("<dir>/**/*.rbs")` (no `FNM_DOTMATCH`): a name starting
/// with `.` never matches and a dot-directory is never entered; `**` does not
/// descend into a symlinked directory; `*.rbs` matches any entry by NAME (a
/// symlink, a dangling link, even a directory — the caller's read skips the
/// unreadable ones). On a case-insensitive volume Ruby folds case, so
/// `b.RBS` matches there and only there.
///
/// Returns `false` when an entry's name is not UTF-8 (skipped here, seen by
/// Ruby), so the caller can stand the `conforms-to` scan down.
fn glob_rbs(dir: &std::path::Path, out: &mut Vec<PathBuf>) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    let mut clean = true;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            clean = false;
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if rbs_name_matches(dir, name) {
            out.push(path.clone());
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            clean &= glob_rbs(&path, out);
        }
    }
    clean
}

/// Issue #159 — the spelling Ruby's `Dir.glob` gives the LITERAL root `dir`
/// (the reference's `RootedGlob.glob(dir, "**/*.rbs")`, which escapes every
/// metacharacter, so `s[x]` and `s{a}` are plain names there too). Measured
/// on macOS (APFS, case-insensitive; Ruby 4.0.5):
///
/// - a segment holding an ASCII letter (`has_magic`'s `ALPHA`) is replaced
///   by the name the volume stores (`replace_real_basename`,
///   `getattrlist(FSOPT_NOFOLLOW)`): `Sig` → `sig`, `/TMP` → `/tmp`, a
///   symlink `lnk` → `Lnk` (the link's own name, not its target's);
/// - a segment without one (`123`, `..`, an all-Hangul name) stays as
///   spelled, NFD bytes included;
/// - a replaced non-ASCII name is composed ([`ospath::compose`]). This
///   function still answers `None` for one (the `conforms-to` scan stands
///   down); [`GlobRootCache::glob_spelling`] returns the composed spelling.
///   A name it cannot find or read answers `None` too.
///
/// Elsewhere Ruby keeps every literal segment as spelled (`FNM_SYSCASE` is
/// 0 off Windows and the real-basename pass is Darwin-only), so the root is
/// returned unchanged. The segments the glob READS (`**`, `*.rbs`) are the
/// raw directory entries on every host: the caller appends those as found.
/// This free function uses a fresh `read_dir` memo; a caller resolving many
/// roots in one pass shares one [`GlobRootCache`] through
/// [`ruby_glob_root_parts`].
pub fn ruby_glob_root(dir: &std::path::Path) -> Option<PathBuf> {
    GlobRootCache::new().glob_root(dir)
}

/// Per-parent `read_dir` memo for [`ruby_glob_root_parts`] (issue #1122).
/// Resolving N gem `sig/` directories under one bundle root shares every
/// ancestor, so each parent is listed once per pass instead of once per sig
/// dir (the old cost was N × entries in `gems/`).
#[derive(Default)]
pub struct GlobRootCache {
    entries: HashMap<PathBuf, Option<Vec<std::ffi::OsString>>>,
    #[cfg(test)]
    read_dir_calls: usize,
}

impl GlobRootCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// [`ruby_glob_root`] sharing this cache's per-parent `read_dir` memo.
    pub fn glob_root(&mut self, dir: &std::path::Path) -> Option<PathBuf> {
        let root = ruby_glob_root_parts(dir, self);
        root.spelling.filter(|_| root.ascii_lettered)
    }

    /// [`ruby_glob_root`] without the `conforms-to` scan's stand-down on a
    /// lettered non-ASCII segment: for callers that pass the path on to the
    /// loader's keying and attribution.
    pub fn glob_spelling(&mut self, dir: &std::path::Path) -> Option<PathBuf> {
        ruby_glob_root_parts(dir, self).spelling
    }

    fn entries(&mut self, parent: &std::path::Path) -> Option<&[std::ffi::OsString]> {
        if !self.entries.contains_key(parent) {
            #[cfg(test)]
            {
                self.read_dir_calls += 1;
            }
            let listed = std::fs::read_dir(parent)
                .ok()
                .map(|entries| entries.flatten().map(|e| e.file_name()).collect());
            self.entries.insert(parent.to_path_buf(), listed);
        }
        self.entries.get(parent).and_then(|e| e.as_deref())
    }
}

/// The spelling Ruby's glob gives one literal root.
struct GlobRoot {
    /// `None` where the on-disk name of a segment cannot be found.
    spelling: Option<PathBuf>,
    /// `false` when a lettered segment is non-ASCII.
    ascii_lettered: bool,
}

fn ruby_glob_root_parts(dir: &std::path::Path, cache: &mut GlobRootCache) -> GlobRoot {
    let unknown = GlobRoot { spelling: None, ascii_lettered: false };
    if !cfg!(target_os = "macos") {
        return GlobRoot { spelling: Some(dir.to_path_buf()), ascii_lettered: true };
    }
    use std::path::Component;
    let Ok(abs) = std::path::absolute(dir) else {
        return unknown;
    };
    // Ruby's `Dir.pwd` is composed but the port's cwd is not: leave its
    // segments alone so keys still match the stats prefixes and path labels.
    let cwd_len = std::env::current_dir()
        .ok()
        .filter(|cwd| abs.starts_with(cwd))
        .map_or(0, |cwd| cwd.components().count());
    // `walk` is the path as spelled (what the OS resolves).
    let mut walk = PathBuf::new();
    let mut spelling = Some(PathBuf::new());
    let mut ascii_lettered = true;
    for (i, c) in abs.components().enumerate() {
        if let Component::Normal(os) = c {
            let Some(name) = os.to_str() else {
                return unknown;
            };
            if !name.bytes().any(|b| b.is_ascii_alphabetic()) {
                push_spelling(&mut spelling, Some(name));
            } else if name.is_ascii() {
                push_spelling(&mut spelling, on_disk_name(&walk, name, cache).as_deref());
            } else {
                ascii_lettered = false;
                if i < cwd_len {
                    push_spelling(&mut spelling, Some(name));
                } else {
                    let found = on_disk_name(&walk, name, cache);
                    let found = found.as_deref().unwrap_or(name);
                    push_spelling(&mut spelling, Some(&ospath::compose(found)));
                }
            }
        } else if let Some(out) = spelling.as_mut() {
            out.push(c.as_os_str());
        }
        walk.push(c.as_os_str());
    }
    GlobRoot { spelling, ascii_lettered }
}

/// Push one rendered segment, or clear the whole spelling when it cannot be
/// rendered (keeping a cleared spelling cleared).
fn push_spelling(out: &mut Option<PathBuf>, part: Option<&str>) {
    match (out.as_mut(), part) {
        (Some(path), Some(part)) => path.push(part),
        _ => *out = None,
    }
}

/// The name `parent` stores for its entry `name`, found the way a
/// case-insensitive lookup resolves it: the entry spelled exactly so, else
/// the one entry equal to it up to ASCII case (for an ASCII name) that is
/// the same file (`symlink_metadata`, so a link is matched as itself). For a
/// lettered non-ASCII name (issue #1122) the file identity alone matches:
/// APFS resolves the other normalization form (or case) to the same stored
/// entry, whose own name is what Ruby composes. `None` when the
/// directory cannot be listed or no stored entry resolves.
fn on_disk_name(parent: &std::path::Path, name: &str, cache: &mut GlobRootCache) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let entries = cache.entries(parent)?;
        if entries.iter().any(|e| e == name) {
            return Some(name.to_string());
        }
        let target = std::fs::symlink_metadata(parent.join(name)).ok()?;
        let ascii = name.is_ascii();
        entries.iter().find_map(|e| {
            let e = e.to_str()?;
            if ascii && !e.eq_ignore_ascii_case(name) {
                return None;
            }
            let m = std::fs::symlink_metadata(parent.join(e)).ok()?;
            (m.dev() == target.dev() && m.ino() == target.ino()).then(|| e.to_string())
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, cache);
        Some(name.to_string())
    }
}

/// Whether `*.rbs` matches the entry `name` in `dir` (see [`glob_rbs`]).
fn rbs_name_matches(dir: &std::path::Path, name: &str) -> bool {
    let n = name.len();
    if n <= 4 || !name.is_char_boundary(n - 4) {
        return false;
    }
    let (stem, ext) = name.split_at(n - 4);
    if ext == ".rbs" {
        return true;
    }
    if !ext.eq_ignore_ascii_case(".rbs") {
        return false;
    }
    // Case-folded only on a case-insensitive volume: the lower-cased spelling
    // then names the very same directory entry.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::symlink_metadata(dir.join(name));
        let b = std::fs::symlink_metadata(dir.join(format!("{stem}.rbs")));
        matches!((a, b), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, stem);
        cfg!(windows)
    }
}

/// Ruby's `File.expand_path`: absolute, with `.` and `..` folded lexically
/// (symlinks are NOT resolved, as there).
fn expand_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = std::path::PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Two-phase ingest for ONE group of RBS sources (the bundled set, the
/// plugin set, a supplied core): PARSE every file and collect every declared
/// name — including class/module-alias targets — into `known_type_names` /
/// `class_alias_targets` FIRST, then ingest in the original order. This is
/// the project path's structure applied to the bundled set, mirroring the
/// reference's `resolve_type_names`, which sees the env COMPLETE when each
/// file's names resolve — a `SourceList` param inside `module Gem` resolves
/// `Gem::SourceList` even though `source_list.rbs` ingests after
/// `rubygems.rbs` (rigor-rs#811). Files that fail to parse are skipped on
/// both passes exactly as before.
fn ingest_group(
    builder: &mut Builder,
    sources: impl Iterator<Item = (Option<conformance::Origin>, &'static str, bool)>,
) {
    let mut parsed: Vec<(
        Option<conformance::Origin>,
        &'static str,
        bool,
        SignatureNode<'static>,
    )> = Vec::new();
    for (origin, code, outside_core) in sources {
        if let Ok(sig) = parse(code) {
            collect_decl_names_into_builder(sig.declarations(), builder);
            parsed.push((origin, code, outside_core, sig));
        }
    }
    for (origin, code, outside_core, sig) in parsed {
        builder.conformance.set_origin(origin);
        builder.decl_source_outside_core = outside_core;
        builder.ingest_sig(code, &sig, None);
    }
    builder.decl_source_outside_core = false;
    builder.conformance.set_origin(None);
}

/// Ingest the build-time-embedded vendored RBS set ([`EMBEDDED_RBS`]) — the
/// default (no `RIGOR_RBS_CORE_DIR`) load path. Each `(relative-path, contents)`
/// entry is fed to the SAME [`ingest_group`] the filesystem path uses, so
/// the index is identical to ingesting the vendored tree from disk. The embedded
/// set is the whole `core/` ⊕ the `DEFAULT_LIBRARIES` stdlib closure already
/// resolved at vendoring time, so no `manifest.yaml` walk is needed here.
/// The core/stdlib provenance set for the active signature source: names
/// declared by the vendored `core/` + `stdlib/` files (never the rigor
/// overlay), or by a supplied `core_root` plus the embedded stdlib closure.
fn embedded_core_stdlib_classes() -> Arc<HashSet<&'static str>> {
    static CACHE: std::sync::OnceLock<Arc<HashSet<&'static str>>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut out = HashSet::new();
            for (n, c) in EMBEDDED_RBS {
                if !is_overlay(n) {
                    for (q, _, _) in declared_arities(c) {
                        out.insert(q);
                    }
                }
            }
            Arc::new(out)
        })
        .clone()
}

fn core_stdlib_classes_for(
    source: &RbsSource,
    core_root: Option<&std::path::Path>,
) -> Arc<HashSet<&'static str>> {
    let mut out = HashSet::new();
    if let Some(dir) = core_root {
        let mut found = Vec::new();
        glob_rbs(dir, &mut found);
        found.sort();
        for f in found {
            if let Ok(code) = std::fs::read_to_string(f) {
                let code: &'static str = intern(&code);
                for (q, _, _) in declared_arities(code) {
                    out.insert(q);
                }
            }
        }
        for (n, c) in EMBEDDED_RBS {
            if !is_overlay(n) && n.starts_with("stdlib/") {
                for (q, _, _) in declared_arities(c) {
                    out.insert(q);
                }
            }
        }
        return Arc::new(out);
    }
    match source {
        RbsSource::Embedded => return embedded_core_stdlib_classes(),
        RbsSource::Override(path) => {
            let dir = std::path::Path::new(path);
            let mut found = Vec::new();
            glob_rbs(dir, &mut found);
            if let Some(root) = dir.parent() {
                let stdlib = root.join("stdlib");
                let mut loaded: HashSet<String> = HashSet::new();
                let mut queue: Vec<String> =
                    DEFAULT_LIBRARIES.iter().map(|s| s.to_string()).collect();
                while let Some(lib) = queue.pop() {
                    if !loaded.insert(lib.clone()) {
                        continue;
                    }
                    let lib_dir = stdlib.join(&lib).join("0");
                    if !lib_dir.is_dir() {
                        continue;
                    }
                    glob_rbs(&lib_dir, &mut found);
                    for dep in manifest_deps(&lib_dir.join("manifest.yaml")) {
                        if !loaded.contains(&dep) {
                            queue.push(dep);
                        }
                    }
                }
            }
            found.sort();
            for f in found {
                if let Ok(code) = std::fs::read_to_string(f) {
                    let code: &'static str = intern(&code);
                    for (q, _, _) in declared_arities(code) {
                        out.insert(q);
                    }
                }
            }
        }
        RbsSource::Stub => {}
    }
    Arc::new(out)
}

fn ingest_embedded(builder: &mut Builder) {
    // Upstream rbs (`core/`, `stdlib/`) first, the rigor-owned overlay LAST —
    // the reference's own load order (`rbs_loader.rb` adds `vendored_gem_sigs/`
    // then `core_overlay/` after the upstream set) so an upstream declaration
    // always wins on conflict. The sorted embed order would otherwise interleave
    // `overlay/` between `core/` and `stdlib/`.
    // One group over the whole set — `resolve_type_names` sees the complete
    // env when names resolve, so every declared name (upstream AND overlay)
    // joins `known_type_names` before any file ingests.
    ingest_group(
        builder,
        EMBEDDED_RBS
            .iter()
            .filter(|(n, _)| !is_overlay(n))
            .chain(EMBEDDED_RBS.iter().filter(|(n, _)| is_overlay(n)))
            .map(|(n, c)| (None, *c, embedded_outside_core(n))),
    );
}

/// Whether an embedded entry belongs to the rigor-owned overlay tree
/// (`vendor/rbs/overlay/…`) rather than the upstream rbs gem's `core`/`stdlib`.
fn is_overlay(rel_path: &str) -> bool {
    rel_path.starts_with("overlay/")
}

/// Issue #3541 — whether an embedded RBS entry sits outside the rbs gem's
/// `core/`/`stdlib/` trees and outside Rigor's `core_overlay/` (the reference's
/// `declared_outside_core_stdlib?` minus `core_overlay_method?`). The overlay's
/// `vendored_gem_sigs/` and `rbs_shims/` are gem signatures, so they count as
/// outside core; `core_overlay/` is core by another route.
fn embedded_outside_core(rel_path: &str) -> bool {
    !(rel_path.starts_with("core/")
        || rel_path.starts_with("stdlib/")
        || rel_path.starts_with("overlay/core_overlay/"))
}

/// Parse the `dependencies:` list out of an RBS stdlib `manifest.yaml`, returning
/// the dependency lib names. Hand-rolled (no YAML crate): the manifests are a
/// trivial, fixed shape — a `dependencies:` key followed by `- name: <lib>`
/// items. A missing/garbled manifest yields no deps (never panics).
fn manifest_deps(path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        // Leave the `dependencies:` block when a new unindented top-level key
        // appears (a line that isn't a list item and isn't indented).
        if in_deps && !line.starts_with(' ') && !line.starts_with('-') {
            in_deps = false;
        }
        if trimmed == "dependencies:" {
            in_deps = true;
            continue;
        }
        if in_deps {
            // Item shape: `- name: psych` (quotes optional).
            if let Some(rest) = trimmed.strip_prefix("- name:") {
                let name = rest.trim().trim_matches(|c| c == '"' || c == '\'');
                if !name.is_empty() {
                    deps.push(name.to_string());
                }
            }
        }
    }
    deps
}

/// Resolve the **last** path component of a `TypeNameNode`'s namespace+name into
/// a `&'static str` (interned). RBS class refs are usually bare (`Object`,
/// `Comparable`), but a namespaced ref (`::Foo::Bar`) resolves to `Bar`.
fn type_name_str(tn: &ruby_rbs::node::TypeNameNode) -> Option<&'static str> {
    let sym = tn.name();
    let s = sym.as_str();
    if s.is_empty() {
        None
    } else {
        Some(intern(s))
    }
}

/// Whether a `TypeNameNode` names a GENUINE top-level declaration — i.e. its
/// namespace is empty. `class Time` ⇒ empty namespace ⇒ `true`; `class
/// Process::Status` ⇒ namespace path `[Process]` ⇒ `false`. Used to refuse
/// treating a namespaced stdlib class registered by its short key as a known
/// top-level class (defect 2).
fn is_toplevel_name(tn: &ruby_rbs::node::TypeNameNode) -> bool {
    tn.namespace().path().iter().next().is_none()
}

/// ADR-0042 Slice 1: the FULLY QUALIFIED name for a class/module decl — the
/// lexical `enclosing` prefix (from lexically-nesting `class`/`module`
/// bodies), then the `TypeNameNode`'s OWN namespace path (`Process::Status`
/// written at top level has namespace path `[Process]`), then its leaf
/// (`type_name_str`), all joined by `"::"`. A genuine top-level decl with no
/// enclosing and no own namespace (`class Time`) returns just `"Time"` — the
/// SAME string as the existing short key, by design (Slice 2's resolution
/// seam). Interned so repeated qualifications of the same name are the same
/// pointer, mirroring `intern`'s use elsewhere.
///
/// `enclosing` is a CHAIN OF LEXICAL SCOPES, innermost LAST, and every element
/// is ALREADY a full path (`["Bundler", "Bundler::Source"]`) — that shape is
/// what `resolve_written_ref`/`resolve_leaf_unique` need (each scope is used as
/// `"{scope}::{ref}"`). So the prefix of this decl is the INNERMOST scope
/// alone, not the join of the whole chain: joining them produced
/// `Bundler::Bundler::Source::Git` for every decl at lexical depth ≥ 3
/// (2026-08-08 probes note §2d.2; depth ≤ 2 was unaffected because a
/// one-element chain joins to itself).
fn qualified_name(enclosing: &[&'static str], tn: &ruby_rbs::node::TypeNameNode) -> &'static str {
    let ns = tn.namespace();
    // An ABSOLUTE declaration name is ROOTED, not nested: `module ::Kernel`
    // written inside `module Gem` reopens the top-level `Kernel`, not a
    // `Gem::Kernel`. Prefixing it with the lexical scope minted a phantom
    // qualified entry that (a) hid the overlay's `def self?.gem` from every
    // qualified ancestor walk that passes through the real `Kernel` — the 22
    // `gem` holes of the 2026-09-09 diff — and (b) made the short leaf
    // `"Kernel"` ambiguous in `short_to_qualified` (two qualified keys), so
    // `resolve_short_unambiguous("Kernel")` declined. Dropping the prefix on
    // `absolute()` is the whole fix; a relative name is unaffected.
    let mut parts: Vec<String> = if ns.absolute() {
        Vec::new()
    } else {
        enclosing.last().map(|s| vec![(*s).to_string()]).unwrap_or_default()
    };
    for seg in ns.path().iter() {
        if let Node::Symbol(sym) = seg {
            parts.push(sym.as_str().to_string());
        }
    }
    if let Some(leaf) = type_name_str(tn) {
        parts.push(leaf.to_string());
    }
    intern(&parts.join("::"))
}

/// The flat return facts of one RBS type node, shared by `def` overloads and
/// attribute members: `(class, nilable, instance, self, void, bot)`. Only a
/// bare concrete `ClassInstanceType` resolves to a class; an `Optional` around
/// one carries the nil bit. Everything else is a decline in the class slot.
fn flat_type_return(
    node: &Node,
    ctx: Option<&FileSigCtx>,
) -> (Option<&'static str>, bool, bool, bool, bool, bool) {
    let bot = matches!(node, Node::BottomType(_));
    let (ret, nilable, instance, self_type, void) = match node {
        Node::ClassInstanceType(ci) => (member_name(ctx, &ci.name()), false, false, false, false),
        // `-> instance` (M2-GO slice 4): the receiver-class instance.
        Node::InstanceType(_) => (None, false, true, false, false),
        // `-> self` — the RECEIVER itself (`String#force_encoding`,
        // `Array#push`, `Object#freeze`). Tracked apart from `instance`
        // because the two differ on the SINGLETON path: `def self.x: ()
        // -> self` returns the class OBJECT, which the flat return slot
        // cannot spell, while `-> instance` there means an instance.
        Node::SelfType(_) => (None, false, false, true, false),
        // `-> void` (ADR-100): tracked as a flag for
        // `static.value-use.void`; the merged return stays None (the
        // engine's Dynamic recovery), so every existing consumer is
        // unchanged.
        Node::VoidType(_) => (None, false, false, false, true),
        // `String?` lowers to `OptionalType(ClassInstanceType String)`.
        // Recurse into the inner type; a nested optional/union/generic
        // inside the optional is not a single concrete class ⇒ None.
        Node::OptionalType(opt) => match opt.type_() {
            Node::ClassInstanceType(ci) => (member_name(ctx, &ci.name()), true, false, false, false),
            Node::InstanceType(_) => (None, true, true, false, false),
            _ => (None, false, false, false, false),
        },
        _ => (None, false, false, false, false),
    };
    (ret, nilable, instance, self_type, void, bot)
}

/// Extract `(return class, arity envelope)` from a method definition by reading
/// its overloads' function types. The return class is resolved only when it is a
/// plain `ClassInstanceType` (a concrete class), or `self`/`instance` mapped to
/// the receiver class by the caller (we record `self` returns as the receiver's
/// own name when known). A union (`bool`), generic, `void`, etc. ⇒ `None`.
///
/// An `Optional` return (`String?`) is unwrapped to its inner
/// `ClassInstanceType` (the class) PLUS a `nilable: true` bit — so a nilable
/// return is preserved, not discarded (it previously fell through to `None` ⇒
/// Dynamic, losing the optionality). The nilable bit obeys the SAME
/// all-overloads-agree discipline as the class: across overloads we adopt the
/// `(class, nilable)` pair only if every resolvable overload agrees on BOTH;
/// any disagreement ⇒ `None` (never guess, never invent nil — being
/// conservative here only loses recall in `possible-nil-receiver`, never an FP).
fn method_signature(
    md: &ruby_rbs::node::MethodDefinitionNode,
    ctx: Option<&FileSigCtx>,
) -> (Option<&'static str>, ArityEnvelope, bool, bool, bool, bool, bool) {
    let mut min: Option<usize> = None;
    let mut max: Option<usize> = Some(0);
    let mut variadic = false;
    // The reference's `arity_eligible?`: ONE ineligible overload disqualifies the
    // whole method, so this latches and is never cleared.
    let mut arity_ineligible = false;
    // The agreed `(class, nilable)` pair across overloads. `ret` carries the
    // class (as before); `ret_nilable` carries the matching nil bit. They move
    // together so a disagreement on EITHER collapses the return to `None`.
    let mut ret: Option<&'static str> = None;
    let mut ret_nilable = false;
    let mut ret_instance = false;
    let mut ret_self = false;
    let mut ret_void = false;
    // `ret_bot` rides the same all-overloads-agree discipline as `ret_void`:
    // `true` iff EVERY overload declares a `bot` return (`Kernel#exit`,
    // `Kernel#exec`) — `Kernel#sleep` (`-> bot | (_Timeout) -> Integer`)
    // and `Kernel#loop` (block-free `-> Enumerator`) disagree and stay
    // `false`, which is exactly what `branch_terminates?`'s member half
    // needs (rigor-rs#1011).
    let mut ret_bot = false;
    let mut ret_seen = false;

    for overload in md.overloads().iter() {
        let Node::MethodDefinitionOverload(ov) = overload else {
            continue;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            continue;
        };
        let Node::FunctionType(ft) = mt.type_() else {
            // `(?) -> untyped` parses as an `UntypedFunctionType`, which exposes
            // no per-arity accessors. The reference's `arity_eligible?` calls
            // that ineligible ("an untyped function has no static arity to
            // enforce") and so disqualifies the whole method; skipping the
            // overload silently — as this arm used to — would instead leave the
            // envelope of the REMAINING overloads standing and arity-check
            // against it.
            arity_ineligible = true;
            continue;
        };

        let required = ft.required_positionals().iter().count();
        let optional = ft.optional_positionals().iter().count();
        let has_rest = ft.rest_positionals().is_some();

        // `arity_eligible?` (`analysis/check_rules.rb`) — a REQUIRED keyword
        // must be passed at the call site but is invisible to a positional
        // count, and a trailing positional (`(Integer, *String, Integer)`)
        // makes the envelope non-contiguous. Either one and the reference
        // computes no envelope at all. `optional_keywords` / `rest_keywords`
        // deliberately do NOT disqualify: they cannot change what a caller
        // must pass positionally.
        if ft.required_keywords().iter().next().is_some()
            || ft.trailing_positionals().iter().next().is_some()
        {
            arity_ineligible = true;
        }

        min = Some(min.map_or(required, |m| m.min(required)));
        if has_rest {
            variadic = true;
        } else {
            let hi = required + optional;
            max = max.map(|m| m.max(hi));
        }

        // Return type: resolve a concrete ClassInstanceType, OR an `Optional`
        // wrapping one (`String?` ⇒ class `String`, nilable), OR the late-bound
        // `instance` base (tracked as a flag, NOT a class — `Time.now: () ->
        // instance` means "an instance of the receiver", which only the LOOKUP
        // knows). Across overloads, only adopt a return if ALL resolvable
        // overloads agree on class, nil bit AND instance-ness; any
        // disagreement ⇒ leave None (never guess).
        let (this_ret, this_nilable, this_instance, this_self, this_void, this_bot) =
            flat_type_return(&ft.return_type(), ctx);
        if !ret_seen {
            ret = this_ret;
            ret_nilable = this_nilable;
            ret_instance = this_instance;
            ret_self = this_self;
            ret_void = this_void;
            ret_bot = this_bot;
            ret_seen = true;
        } else if ret != this_ret
            || ret_nilable != this_nilable
            || ret_instance != this_instance
            || ret_self != this_self
            || ret_void != this_void
            || ret_bot != this_bot
        {
            // Disagreement on class, nilability, instance-ness, void-ness or
            // bot-ness ⇒ drop the return entirely (and with it every flag),
            // the conservative choice.
            ret = None;
            ret_nilable = false;
            ret_instance = false;
            ret_self = false;
            ret_void = false;
            ret_bot = false;
        }
    }

    let arity = if arity_ineligible {
        None
    } else {
        Some((min.unwrap_or(0), if variadic { None } else { max }))
    };
    // `ret_nilable` is only meaningful when `ret` is Some; callers read it via
    // `method_return_nilable`, which gates on `ret` being present.
    // `ret_instance` / `ret_self` are call-site-late: they say "the receiver",
    // which only the LOOKUP knows. The instance insert path turns either into
    // the `SELF_RETURN` sentinel; the singleton path reads `ret_instance` alone
    // (a singleton `-> self` is the class OBJECT, unspellable here ⇒ declines).
    // When either is set, `ret` is None, so no other consumer changes.
    (ret, arity, ret_nilable, ret_instance, ret_self, ret_void, ret_bot)
}

/// The TUPLE return of a method definition, as an ordered element-shape list —
/// the structured companion of [`method_signature`]'s flat return slot, which
/// collapses a tuple to `None`.
///
/// `Some(elements)` only when EVERY overload's return type is a tuple AND all
/// overloads agree on the element shapes — the same all-overloads-agree
/// discipline the flat return path applies (never guess across a divergent
/// signature). A non-tuple return, a mixed set, or no overload at all ⇒ `None`,
/// which leaves the existing flat path (and its `Dynamic` recovery) untouched.
///
/// An `Optional` tuple (`-> [String, String]?`) is deliberately NOT unwrapped:
/// the reference translates it to a `Tuple | nil` union, which this descriptor
/// cannot carry, and inventing the non-nil half would be unsound.
fn tuple_return(
    md: &ruby_rbs::node::MethodDefinitionNode,
    ctx: Option<&FileSigCtx>,
) -> Option<Vec<RbsReturnShape>> {
    let mut agreed: Option<Vec<RbsReturnShape>> = None;
    let mut seen = false;
    for overload in md.overloads().iter() {
        let Node::MethodDefinitionOverload(ov) = overload else {
            continue;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            continue;
        };
        let Node::FunctionType(ft) = mt.type_() else {
            continue;
        };
        let this = match ft.return_type() {
            Node::TupleType(t) => Some(t.types().iter().map(|e| return_shape(&e, ctx)).collect()),
            _ => None,
        };
        if !seen {
            agreed = this;
            seen = true;
        } else if agreed != this {
            return None;
        }
    }
    agreed
}

/// Translate one RBS type node into an [`RbsReturnShape`] — the rigor-rs
/// analogue of the reference's `RbsTypeTranslator.translate`
/// (`rbs_type_translator.rb:63`), restricted to the two shapes the descriptor
/// models. Everything else degrades to [`RbsReturnShape::Unknown`]
/// (`Dynamic[top]`), exactly as the reference's translator falls back to
/// `Type::Combinator.untyped` for a shape with no handler.
fn return_shape(node: &Node, ctx: Option<&FileSigCtx>) -> RbsReturnShape {
    match node {
        Node::ClassInstanceType(ci) => match member_name_shape(ctx, &ci.name()) {
            Some(name) => RbsReturnShape::Class(name),
            None => RbsReturnShape::Unknown,
        },
        Node::TupleType(t) => {
            RbsReturnShape::Tuple(t.types().iter().map(|e| return_shape(&e, ctx)).collect())
        }
        _ => RbsReturnShape::Unknown,
    }
}

/// The element class name a tuple return RECORDS: the bundled path keeps
/// [`written_type_name`]'s resolved-looking spelling (no `::` marker — the
/// shapes mint verbatim), while a project ctx records the
/// post-`resolve_type_names` name (`::`-anchored) for the lookup-time member
/// resolver to pin.
fn member_name_shape(
    ctx: Option<&FileSigCtx>,
    tn: &ruby_rbs::node::TypeNameNode,
) -> Option<&'static str> {
    match ctx {
        None => written_type_name(tn),
        Some(c) => project_member_name(c, tn),
    }
}

/// The name of a type REFERENCE as written: the `TypeNameNode`'s namespace path
/// joined to its leaf (`Process::Status`), the same spelling
/// [`qualified_name`] builds for a DECLARATION — so an element class name can be
/// looked up in the ADR-0042 qualified registry. A bare reference (`Integer`)
/// yields just the leaf, matching the short-key map. Leading `::` is dropped
/// (the registry keys carry no root marker), mirroring [`qualified_name`].
fn written_type_name(tn: &ruby_rbs::node::TypeNameNode) -> Option<&'static str> {
    let leaf = type_name_str(tn)?;
    let mut parts: Vec<String> = Vec::new();
    for seg in tn.namespace().path().iter() {
        if let Node::Symbol(sym) = seg {
            parts.push(sym.as_str().to_string());
        }
    }
    if parts.is_empty() {
        return Some(leaf);
    }
    parts.push(leaf.to_string());
    Some(intern(&parts.join("::")))
}

/// ADR-0042 Slice 5: the name of a type REFERENCE as written, KEEPING the
/// leading `"::"` of an absolute reference (`include ::Digest::Instance` ⇒
/// `"::Digest::Instance"`; `< Digest::Class` ⇒ `"Digest::Class"`; a bare
/// `< Base` ⇒ `"Base"`). Unlike [`written_type_name`] (which drops the root
/// marker to match the registry key spelling), the absolute bit is load-bearing
/// here: the qualified resolver must NOT walk an absolute reference through the
/// enclosing lexical scopes.
fn written_ref(tn: &ruby_rbs::node::TypeNameNode) -> Option<&'static str> {
    let leaf = type_name_str(tn)?;
    let ns = tn.namespace();
    let mut s = String::new();
    if ns.absolute() {
        s.push_str("::");
    }
    for seg in ns.path().iter() {
        if let Node::Symbol(sym) = seg {
            s.push_str(sym.as_str());
            s.push_str("::");
        }
    }
    if s.is_empty() {
        return Some(leaf);
    }
    s.push_str(leaf);
    Some(intern(&s))
}

/// Issue #168: the per-FILE resolution context a PROJECT signature is ingested
/// under — the port's analogue of `RBS::Environment#resolve_signature` running
/// per source file (`Environment#resolve_type_names` resolves each source's
/// declarations independently). Two knobs:
///
/// * `use_map` — the file's `use` clauses as `UseMap::build_map` produces
///   them: `use Foo::Impl` ⇒ `"Impl" -> "Foo::Impl"`, `use Foo::Impl as B` ⇒
///   `"B" -> "Foo::Impl"`, `use Foo::*` ⇒ every known type `Foo::X`
///   contributes `"X" -> "Foo::X"` (the expansion table is the env-wide
///   known-type set, exactly as `UseMap::Table`). Targets are stored WITHOUT
///   the leading `::`; hits re-anchor them (`UseMap` targets are absolute by
///   construction).
/// * `root_only` — the `# resolve-type-names: false` magic comment: the
///   file's type names pass through unresolved and the reference's
///   `DefinitionBuilder` `absolute!`s them — i.e. they become ROOT-relative
///   as written. The `use` map is skipped in that file too: the directive
///   disables `resolve_signature` wholesale.
///
/// Both are per-file by construction — one file's directives never reach a
/// sibling's resolution.
#[derive(Default)]
struct FileSigCtx {
    /// `# resolve-type-names: false` was the file's leading comment.
    root_only: bool,
    /// bare-name → qualified target (no `::` marker), per `UseMap::build_map`.
    use_map: HashMap<&'static str, &'static str>,
    /// A `use X::*` wildcard whose namespace has no `children` entry — the
    /// reference's `children.fetch` raises `KeyError` there and the whole run
    /// dies with an internal-analyzer-error row (its message embeds a Ruby
    /// object address, so even the row's text is not reproducible). The ingest
    /// flags it so `ingest_project_dirs` can stand the conformance scan down.
    bad_wildcard: bool,
}

/// The reference recognises `# resolve-type-names:` only as the file's LEADING
/// content — `RBS::Parser.magic_comment` anchors `\A` at `buf.content` offset 0
/// with `#\s*resolve-type-names\s*:\s+(true|false)$` — so a blank first line, a
/// different leading comment, or any later line carrying the text does NOT
/// disable resolution there. Mirror that shape exactly.
fn resolve_type_names_disabled(code: &str) -> bool {
    let line = code.lines().next().unwrap_or("");
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix("resolve-type-names") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix(':') else {
        return false;
    };
    // `\s+` after the colon is required; the value must be the whole line tail.
    if !rest.starts_with([' ', '\t']) {
        return false;
    }
    rest.trim_start() == "false"
}

/// Build a file's [`FileSigCtx`]: the magic comment, plus `UseMap::build_map`
/// over the signature's `use` directives. `children` is the env-wide
/// namespace-children table (`UseMap::Table#compute_children` — `Foo` → every
/// known type directly under `Foo`), which the ingest's project pre-pass
/// fills before any file resolves so a wildcard sees declarations from EVERY
/// project file, not just those already ingested.
fn file_sig_ctx(
    sig: &SignatureNode<'_>,
    code: &str,
    children: &HashMap<&'static str, Vec<&'static str>>,
) -> FileSigCtx {
    let mut ctx = FileSigCtx {
        root_only: resolve_type_names_disabled(code),
        ..Default::default()
    };
    for directive in sig.directives().iter() {
        let Node::Use(use_) = directive else {
            continue;
        };
        for clause in use_.clauses().iter() {
            match clause {
                Node::UseSingleClause(sc) => {
                    // `use Foo::Impl [as B]` — the map key is the NEW name
                    // when `as` is present, else the type's own leaf
                    // (`@map[clause.type_name.name]` in `build_map`). The
                    // target `absolute!`s; the map stores it without `::`.
                    let Some(target) = written_ref(&sc.type_name()) else {
                        continue;
                    };
                    let target = intern(target.strip_prefix("::").unwrap_or(target));
                    let key = match sc.new_name() {
                        Some(new_name) => intern(new_name.as_str()),
                        None => match type_name_str(&sc.type_name()) {
                            Some(leaf) => leaf,
                            None => continue,
                        },
                    };
                    ctx.use_map.insert(key, target);
                }
                Node::UseWildcardClause(wc) => {
                    // `use Foo::*` — `table.children.fetch(ns.absolute!).each
                    // { @map[child.name] = child }`: every known type directly
                    // under `Foo` maps its leaf to the full path. `fetch`
                    // RAISES when the namespace has no children entry — `use
                    // Nowhere::*`, and `use EmptyMod::*` alike — and the
                    // reference's whole run dies there. The port maps nothing
                    // and flags it (`bad_wildcard`), which is the unverifiable
                    // signal `ingest_project_dirs` stands the scan down on.
                    if let Some(ns) = namespace_path_str(&wc.namespace()) {
                        match children.get(ns) {
                            Some(list) => {
                                for &child in list {
                                    if let Some(leaf) = child.rsplit("::").next() {
                                        ctx.use_map.insert(intern(leaf), child);
                                    }
                                }
                            }
                            None => ctx.bad_wildcard = true,
                        }
                    }
                }
                _ => {}
            }
        }
    }
    ctx
}

/// A `NamespaceNode` (the `Foo` of `use Foo::*`) as a qualified string, root
/// marker dropped (`ns.absolute!` in the reference produces the same
/// `Foo`/`::Foo`-canonical key the `children` table is built on).
fn namespace_path_str(ns: &ruby_rbs::node::NamespaceNode) -> Option<&'static str> {
    let mut parts: Vec<String> = Vec::new();
    for seg in ns.path().iter() {
        if let Node::Symbol(sym) = seg {
            parts.push(sym.as_str().to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(intern(&parts.join("::")))
    }
}

/// The type name a PROJECT signature's member records, resolved the way the
/// reference's `resolve_type_names` leaves it before the build — see
/// [`FileSigCtx`]. `None` (`ctx` absent ⇒ bundled/plugin path) falls back to
/// [`type_name_str`]'s flat leaf, byte-identical to the previous behaviour.
fn member_name(ctx: Option<&FileSigCtx>, tn: &ruby_rbs::node::TypeNameNode) -> Option<&'static str> {
    match ctx {
        None => type_name_str(tn),
        Some(c) => project_member_name(c, tn),
    }
}

/// [`written_ref`] under a project ctx — the `_written` header references
/// (superclass / include / prepend / module self-type) record the
/// post-`resolve_type_names` name so the qualified resolver sees the same
/// spelling the reference's `DefinitionBuilder` consumed.
fn written_ref_ctx(
    ctx: Option<&FileSigCtx>,
    tn: &ruby_rbs::node::TypeNameNode,
) -> Option<&'static str> {
    match ctx {
        None => written_ref(tn),
        Some(c) => project_member_name(c, tn),
    }
}

/// `resolve_type_names` for one member reference — `UseMap::resolve?` +
/// `absolute_type_name`:
///
/// * `::Foo::Bar` passes through untouched (an absolute name never looks up
///   the `use` map — `resolve?` returns early);
/// * `root_only` (`resolve-type-names: false`) ⇒ the name `absolute!`s to the
///   root spelling: `"::" + written`;
/// * else the `use` map: a BARE `Baz` looks up `Baz`; a `Foo::Bar` looks up
///   its HEAD `Foo` only (`resolve?` maps `hd`, keeping the tail). A hit
///   re-anchors `"::" + target [:: + tail]`; a miss keeps the written path —
///   the `resolver.resolve || type_name` fallback, which the builder then
///   resolves lexically / `absolute!`s at lookup time.
fn project_member_name(
    ctx: &FileSigCtx,
    tn: &ruby_rbs::node::TypeNameNode,
) -> Option<&'static str> {
    let written = written_ref(tn)?;
    if written.starts_with("::") {
        return Some(written);
    }
    if ctx.root_only {
        return Some(intern(&format!("::{written}")));
    }
    let (head, rest) = match written.split_once("::") {
        Some((h, r)) => (h, Some(r)),
        None => (written, None),
    };
    match ctx.use_map.get(head) {
        Some(&target) => match rest {
            Some(tail) => Some(intern(&format!("::{target}::{tail}"))),
            None => Some(intern(&format!("::{target}"))),
        },
        None => Some(written),
    }
}

/// Whether an annotation string is the reference's `rigor:v1:return:`
/// directive: the reference pattern requires whitespace after the colon and a
/// non-empty payload (`\Arigor:v1:return:\s+(?<payload>\S(?:.*\S)?)\s*\z`).
/// `RbsExtended.pure_annotation?`: the bare `%a{pure}` spelling, surrounding
/// whitespace tolerated.
fn is_pure_annotation(annotation: &str) -> bool {
    annotation.trim() == "pure"
}

fn is_return_override_directive(annotation: &str) -> bool {
    let Some(rest) = annotation.strip_prefix("rigor:v1:return:") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    first.is_whitespace() && !rest.trim().is_empty()
}

/// Whether one RBS overload node carries `%a{implicitly-returns-nil}` — the
/// overload annotation the reference reads through
/// `OptimisticOrigin.optimistic_overload?`.
fn overload_implicitly_returns_nil(
    ov: &ruby_rbs::node::MethodDefinitionOverloadNode<'_>,
) -> bool {
    ov.annotations().iter().any(|annotation| {
        matches!(annotation, Node::Annotation(a) if a.string().as_str() == "implicitly-returns-nil")
    })
}

/// Retain the per-overload positional-parameter shapes of a method definition —
/// the ATM substrate (Slice 1). Unlike [`method_signature`], which collapses all
/// overloads into a single `(min, max)` arity envelope, this keeps every overload
/// as its own [`OverloadSignature`], with required/optional positionals carried as
/// one-level [`RetainedParamType`] tags plus presence flags for the shapes a later
/// argument check treats coarsely (rest / keywords / trailing). One entry per RBS
/// overload, in declaration order. `code` is the RBS source the definition was
/// parsed from, used to slice verbatim written forms for `RetainedParamType::Other`.
fn method_overloads(
    md: &ruby_rbs::node::MethodDefinitionNode,
    code: &str,
    ctx: Option<&FileSigCtx>,
    enclosing: &[&'static str],
    b: &Builder,
) -> Vec<OverloadSignature> {
    let return_override = md.annotations().iter().any(|annotation| {
        matches!(
            annotation,
            Node::Annotation(a) if is_return_override_directive(a.string().as_str())
        )
    });
    let inferred_signature = md.annotations().iter().any(|annotation| {
        matches!(
            annotation,
            Node::Annotation(a) if a.string().as_str().trim() == "rigor:v1:inferred-signature"
        )
    });
    let member_pure = md.annotations().iter().any(|annotation| {
        matches!(annotation, Node::Annotation(a) if is_pure_annotation(a.string().as_str()))
    });
    // Upstream #1430: `MethodParameterBinder#apply_rbs_overloads` returns early
    // unless every overload exposes `required_positionals`; `(?) -> untyped`
    // is an `UntypedFunctionType` with no parameter list.
    let has_untyped_overload = md.overloads().iter().any(|overload| {
        let Node::MethodDefinitionOverload(ov) = overload else {
            return false;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            return false;
        };
        !matches!(mt.type_(), Node::FunctionType(_))
    });
    let mut out: Vec<OverloadSignature> = Vec::new();
    for overload in md.overloads().iter() {
        let Node::MethodDefinitionOverload(ov) = overload else {
            continue;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            continue;
        };
        let Node::FunctionType(ft) = mt.type_() else {
            continue;
        };
        // A method type may bind its own type parameters, and rbs 4.1 started
        // using BOUNDED ones in core signatures (`def fetch: … | [I < _ToInt,
        // T] (I index) { (I index) -> T } -> (E | T)`). The bounds ride the
        // signature in `type_param_bounds` and the params keep their raw
        // `Variable` leaves: the reference substitutes a bound ONLY when
        // collecting the multi-overload parameter set (`resolve_param_bounds`),
        // while the single-overload channel walks the raw `param.type` — where
        // a bare variable admits `nil` and is never faithfully checkable, so it
        // declines there.
        let bounds = method_type_param_bounds(&mt, code, ctx, enclosing, b);
        let method_params = type_param_names(mt.type_params());
        let required_positionals = ft
            .required_positionals()
            .iter()
            .map(|p| param_node_type(&p, code, ctx, enclosing, b))
            .collect();
        let optional_positionals = ft
            .optional_positionals()
            .iter()
            .map(|p| param_node_type(&p, code, ctx, enclosing, b))
            .collect();
        let required_positional_names = ft
            .required_positionals()
            .iter()
            .map(|p| param_node_name(&p))
            .collect();
        let optional_positional_names = ft
            .optional_positionals()
            .iter()
            .map(|p| param_node_name(&p))
            .collect();
        let keyword_entry = |key: &Node, value: &Node| -> Option<(&'static str, RetainedParamType)> {
            let Node::Symbol(sym) = key else {
                return None;
            };
            let ty = match value {
                Node::FunctionParam(fp) => {
                    retained_param_type(&fp.type_(), code, ctx, enclosing, b)
                }
                other => RetainedParamType::Other(node_written_form(other, code)),
            };
            Some((intern(sym.as_str()), ty))
        };
        let required_keywords = ft
            .required_keywords()
            .iter()
            .filter_map(|(key, value)| keyword_entry(&key, &value))
            .collect();
        let optional_keywords = ft
            .optional_keywords()
            .iter()
            .filter_map(|(key, value)| keyword_entry(&key, &value))
            .collect();
        let rest_keyword = ft.rest_keywords().map(|p| match p {
            Node::FunctionParam(fp) => {
                retained_param_type(&fp.type_(), code, ctx, enclosing, b)
            }
            other => RetainedParamType::Other(node_written_form(&other, code)),
        });
        out.push(OverloadSignature {
            required_positionals,
            optional_positionals,
            required_positional_names,
            optional_positional_names,
            required_keywords,
            optional_keywords,
            rest_keyword,
            has_untyped_overload,
            has_rest_positionals: ft.rest_positionals().is_some(),
            has_required_keywords: ft.required_keywords().iter().next().is_some(),
            has_optional_keywords: ft.optional_keywords().iter().next().is_some(),
            has_rest_keywords: ft.rest_keywords().is_some(),
            has_trailing_positionals: ft.trailing_positionals().iter().next().is_some(),
            block_required: mt.block().is_some_and(|b| b.required()),
            has_block: mt.block().is_some(),
            type_param_bounds: bounds,
            type_param_names: method_params,
            implicitly_returns_nil: overload_implicitly_returns_nil(&ov),
            return_type: retained_param_type(&ft.return_type(), code, ctx, enclosing, b),
            return_form: normalized_written_form(&ft.return_type(), code, out.len()),
            return_shape: retained_const_type(&ft.return_type(), ctx, enclosing, b),
            return_override,
            inferred_signature,
            pure_annotation: member_pure
                || ov.annotations().iter().any(|annotation| {
                    matches!(annotation, Node::Annotation(a) if is_pure_annotation(a.string().as_str()))
                }),
        });
    }
    out
}

/// [`node_written_form`] normalised for EQUALITY comparison: whitespace runs
/// collapse to one space and the ends are trimmed, so a return type wrapped
/// across lines in the RBS source compares equal to the same type written on
/// one line. An unavailable slice becomes a per-overload sentinel so it never
/// compares equal to another overload's return (the conservative direction:
/// "these overloads disagree" only ever makes a consumer answer LESS).
fn normalized_written_form(node: &Node, code: &str, ordinal: usize) -> String {
    let raw = node_written_form(node, code);
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        format!("\0unresolved{ordinal}")
    } else {
        normalized
    }
}

/// The upper bounds a method type declares for its own type parameters, as
/// `(variable name, bound)` pairs — `[I < _ToInt, T]` yields one entry for `I`
/// and none for `T`. A `Vec` rather than a map: a method type binds a handful of
/// parameters at most, so a linear scan beats hashing. Unbounded parameters are
/// omitted entirely, so a lookup miss means "genuinely unconstrained".
fn method_type_param_bounds(
    mt: &ruby_rbs::node::MethodTypeNode,
    code: &str,
    ctx: Option<&FileSigCtx>,
    enclosing: &[&'static str],
    b: &Builder,
) -> Vec<(&'static str, RetainedParamType)> {
    mt.type_params()
        .iter()
        .filter_map(|tp| {
            let Node::TypeParam(p) = tp else {
                return None;
            };
            let bound = p.upper_bound()?;
            let sym = p.name();
            let name = sym.as_str();
            if name.is_empty() {
                return None;
            }
            // The bound is resolved with NO bounds in scope: a bound that
            // itself mentions a sibling variable is not a shape rbs core uses,
            // and resolving it would need fixpoint ordering for no gain.
            Some((intern(name), retained_param_type(&bound, code, ctx, enclosing, b)))
        })
        .collect()
}

/// Resolve a positional-parameter node (`RBS::Types::Function::Param`, whose
/// `.type_()` is the parameter's type) into a one-level [`RetainedParamType`].
fn param_node_type(
    param: &Node,
    code: &str,
    ctx: Option<&FileSigCtx>,
    enclosing: &[&'static str],
    b: &Builder,
) -> RetainedParamType {
    match param {
        Node::FunctionParam(fp) => retained_param_type(&fp.type_(), code, ctx, enclosing, b),
        // Defensive: a positional that isn't a FunctionParam node (shouldn't
        // occur) is retained verbatim as an `Other` leaf.
        other => RetainedParamType::Other(node_written_form(other, code)),
    }
}

/// The declared name of a positional parameter (`str` in `(String str)`), or
/// `None` when the RBS omits it. Feeds the reference's ``parameter `str' of ``
/// message prefix on a single-overload argument-type mismatch.
fn param_node_name(param: &Node) -> Option<&'static str> {
    match param {
        Node::FunctionParam(fp) => fp.name().map(|s| intern(s.as_str())),
        _ => None,
    }
}

/// rigor-rs#878 — lower one RBS constant-declaration type node to a
/// [`RbsConstantShape`], mirroring the `RbsTypeTranslator` arms
/// (`translate_class_instance`, `translate_literal`, `translate_tuple`,
/// `translate_record`, `translate_union`, `translate_optional`,
/// `translate_bool`, `translate_nil`, `translate_proc_nominal`,
/// `translate_class_singleton`, `translate_alias`, `translate_intersection`).
/// Class-instance and alias names get the same env-resolved spelling
/// [`retained_param_type`] records (`resolve_lexical_name` /
/// `resolve_lexical_type_name` against the live [`Builder`]); anything whose
/// translation needs a context a constant never has — a variable, `self`,
/// `instance`, an interface — collapses to [`RbsConstantShape::Unknown`].
/// Convert one retained constant shape to a retained parameter shape for
/// generic alias substitution (`type t[T] = T; t[String]`). Only the
/// truthiness-relevant leaves are exact; the rest keep the same truthiness
/// through the `Other` spelling (rigor-rs#1311).
fn shape_to_retained(shape: &RbsConstantShape) -> RetainedParamType {
    match shape {
        RbsConstantShape::ClassInstance(name, args) => RetainedParamType::ClassInstance(
            name,
            args.iter().map(shape_to_retained).collect(),
        ),
        RbsConstantShape::ClassSingleton(name) => RetainedParamType::Singleton(name),
        RbsConstantShape::Proc => RetainedParamType::Proc("^".to_string()),
        RbsConstantShape::Tuple(items) => {
            RetainedParamType::Tuple(items.iter().map(shape_to_retained).collect())
        }
        RbsConstantShape::Record(fields) => RetainedParamType::Record(
            fields
                .iter()
                .map(|(k, t, opt)| {
                    (
                        rigor_types::ShapeKey::Sym((*k).to_string()),
                        shape_to_retained(t),
                        *opt,
                    )
                })
                .collect(),
        ),
        RbsConstantShape::Literal(scalar) => RetainedParamType::Literal(scalar.clone()),
        RbsConstantShape::Nil => RetainedParamType::Other("nil".to_string()),
        RbsConstantShape::Bool => RetainedParamType::Bool,
        RbsConstantShape::SelfType => RetainedParamType::Other("self".to_string()),
        RbsConstantShape::InstanceType => RetainedParamType::Other("instance".to_string()),
        RbsConstantShape::Optional(inner) => {
            RetainedParamType::Optional(Box::new(shape_to_retained(inner)))
        }
        RbsConstantShape::Union(items) => {
            RetainedParamType::Union(items.iter().map(shape_to_retained).collect())
        }
        RbsConstantShape::Intersection(items) => {
            RetainedParamType::Intersection(items.iter().map(shape_to_retained).collect())
        }
        RbsConstantShape::Alias(name, args) => RetainedParamType::Alias(
            name,
            args.iter().map(shape_to_retained).collect(),
        ),
        RbsConstantShape::Variable(name) => RetainedParamType::Variable(name),
        RbsConstantShape::Top => RetainedParamType::Other("top".to_string()),
        RbsConstantShape::Bot => RetainedParamType::Other("bot".to_string()),
        RbsConstantShape::Unknown => RetainedParamType::Other("untyped".to_string()),
    }
}

fn retained_const_type(
    node: &Node,
    ctx: Option<&FileSigCtx>,
    enclosing: &[&'static str],
    b: &Builder,
) -> RbsConstantShape {
    match node {
        Node::ClassInstanceType(ci) => match written_ref_ctx(ctx, &ci.name()) {
            Some(written) => {
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_name(written, enclosing, b).unwrap_or(stripped)
                };
                RbsConstantShape::ClassInstance(
                    name,
                    ci.args()
                        .iter()
                        .map(|a| retained_const_type(&a, ctx, enclosing, b))
                        .collect(),
                )
            }
            None => RbsConstantShape::Unknown,
        },
        Node::ClassSingletonType(t) => match written_ref_ctx(ctx, &t.name()) {
            Some(written) => {
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_name(written, enclosing, b).unwrap_or(stripped)
                };
                RbsConstantShape::ClassSingleton(name)
            }
            None => RbsConstantShape::Unknown,
        },
        Node::AliasType(a) => match written_ref_ctx(ctx, &a.name()) {
            Some(written) => {
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_type_name(written, enclosing, b).unwrap_or(stripped)
                };
                RbsConstantShape::Alias(
                    name,
                    a.args()
                        .iter()
                        .map(|a| retained_const_type(&a, ctx, enclosing, b))
                        .collect(),
                )
            }
            None => RbsConstantShape::Unknown,
        },
        Node::LiteralType(l) => match l.literal() {
            Node::Integer(i) => {
                let repr = i.string_representation();
                match repr.as_str().parse::<i64>() {
                    Ok(v) => RbsConstantShape::Literal(rigor_types::Scalar::Int(v)),
                    // A literal past i64 pins its decimal spelling, the same
                    // convention `Scalar::BigInt` uses for source literals.
                    Err(_) => RbsConstantShape::Literal(rigor_types::Scalar::BigInt(
                        repr.as_str().to_string(),
                    )),
                }
            }
            Node::String(s) => RbsConstantShape::Literal(rigor_types::Scalar::Str(
                s.string().as_str().to_string(),
            )),
            Node::Symbol(s) => {
                RbsConstantShape::Literal(rigor_types::Scalar::Sym(s.as_str().to_string()))
            }
            Node::Bool(v) => RbsConstantShape::Literal(rigor_types::Scalar::Bool(v.value())),
            _ => RbsConstantShape::Unknown,
        },
        Node::TupleType(t) => RbsConstantShape::Tuple(
            t.types()
                .iter()
                .map(|e| retained_const_type(&e, ctx, enclosing, b))
                .collect(),
        ),
        Node::UnionType(u) => RbsConstantShape::Union(
            u.types()
                .iter()
                .map(|t| retained_const_type(&t, ctx, enclosing, b))
                .collect(),
        ),
        Node::OptionalType(o) => RbsConstantShape::Optional(Box::new(retained_const_type(
            &o.type_(),
            ctx,
            enclosing,
            b,
        ))),
        Node::IntersectionType(i) => RbsConstantShape::Intersection(
            i.types()
                .iter()
                .map(|t| retained_const_type(&t, ctx, enclosing, b))
                .collect(),
        ),
        Node::RecordType(r) => {
            let mut fields = Vec::new();
            for (k, f) in r.all_fields().iter() {
                // The `RBSString`/`Symbol` accessors borrow the parser arena,
                // so the key is interned on the spot rather than carried.
                let key = match &k {
                    Node::Symbol(s) => intern(s.as_str()),
                    Node::String(s) => intern(s.string().as_str()),
                    // A record key that is not a name — not reachable through
                    // the RBS grammar today — declines the WHOLE record rather
                    // than guess a member name.
                    _ => return RbsConstantShape::Unknown,
                };
                let Node::RecordFieldType(rf) = f else {
                    return RbsConstantShape::Unknown;
                };
                fields.push((
                    key,
                    retained_const_type(&rf.type_(), ctx, enclosing, b),
                    !rf.required(),
                ));
            }
            RbsConstantShape::Record(fields)
        }
        Node::ProcType(_) => RbsConstantShape::Proc,
        Node::VariableType(v) => {
            let name = v.name();
            if name.as_str().is_empty() {
                RbsConstantShape::Unknown
            } else {
                RbsConstantShape::Variable(intern(name.as_str()))
            }
        }
        Node::BoolType(_) => RbsConstantShape::Bool,
        Node::NilType(_) => RbsConstantShape::Nil,
        Node::SelfType(_) => RbsConstantShape::SelfType,
        Node::InstanceType(_) => RbsConstantShape::InstanceType,
        // `translate_top` / `translate_bot` stay apart from `Unknown`
        // (`untyped`/`class`/variable/interface): a union with `top` collapses
        // to `Top`, and an intersection with `bot` picks `Bot` (rigor-rs#1343).
        Node::TopType(_) | Node::VoidType(_) => RbsConstantShape::Top,
        Node::BottomType(_) => RbsConstantShape::Bot,
        _ => RbsConstantShape::Unknown,
    }
}

/// Lower one RBS type node to a [`RetainedParamType`] tag (ATM substrate). The
/// named kinds — class instance, `type` alias, `interface — and the structural
/// wrappers `Union` / `Optional` / `Tuple` are recognised and recurse into
/// their type arguments / members; a bare `Variable` keeps its name (method
/// bounds are applied by consumers, not here); every other shape collapses to
/// [`RetainedParamType::Other`] carrying the verbatim written form sliced from
/// `code`.
fn retained_param_type(
    node: &Node,
    code: &str,
    ctx: Option<&FileSigCtx>,
    enclosing: &[&'static str],
    b: &Builder,
) -> RetainedParamType {
    match node {
        Node::VariableType(v) => {
            let name = v.name();
            if name.as_str().is_empty() {
                RetainedParamType::Other(node_written_form(node, code))
            } else {
                RetainedParamType::Variable(intern(name.as_str()))
            }
        }
        Node::ClassInstanceType(ci) => match written_ref_ctx(ctx, &ci.name()) {
            Some(written) => {
                // rigor-rs#811: the retained name is the reference's
                // post-`resolve_type_names` spelling — `param.type.to_s`
                // renders the env-resolved name (`expected Thread::Mutex`,
                // `expected Gem::SourceList`), never the written leaf. The
                // written form keeps its namespace (`member_name`'s flat
                // leaf collapsed `Thread::Mutex` to `Mutex` for the bundled
                // path — the source of the drifted labels); lexical
                // resolution then chases class/module aliases
                // (`Mutex` ⇒ `Thread::Mutex`). An unresolvable name keeps
                // the written spelling, which renders identically when the
                // written form was already qualified. A `resolve-type-names:
                // false` file skips resolution wholesale — the reference's
                // `resolve_signature` stands down there, so the name stays
                // as written (`::`-marker dropped for display).
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_name(written, enclosing, b).unwrap_or(stripped)
                };
                RetainedParamType::ClassInstance(
                    name,
                    ci.args()
                        .iter()
                        .map(|a| retained_param_type(&a, code, ctx, enclosing, b))
                        .collect(),
                )
            }
            None => RetainedParamType::Other(node_written_form(node, code)),
        },
        Node::AliasType(a) => match written_ref_ctx(ctx, &a.name()) {
            Some(written) => {
                // Type-alias names resolve through the non-class arm of
                // `TypeNameResolver#resolve`: a bare `selector` inside
                // `class String` retains `String::selector` (rigor-rs#463),
                // `Foo::bar` resolves its namespace then needs the leaf
                // declared beneath. `resolve-type-names: false` keeps the
                // written name (`::`-marker dropped) — see ClassInstance.
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_type_name(written, enclosing, b).unwrap_or(stripped)
                };
                RetainedParamType::Alias(
                    name,
                    a.args()
                        .iter()
                        .map(|a| retained_param_type(&a, code, ctx, enclosing, b))
                        .collect(),
                )
            }
            None => RetainedParamType::Other(node_written_form(node, code)),
        },
        Node::InterfaceType(i) => match written_ref_ctx(ctx, &i.name()) {
            Some(written) => {
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_type_name(written, enclosing, b).unwrap_or(stripped)
                };
                RetainedParamType::Interface(
                    name,
                    i.args()
                        .iter()
                        .map(|a| retained_param_type(&a, code, ctx, enclosing, b))
                        .collect(),
                )
            }
            None => RetainedParamType::Other(node_written_form(node, code)),
        },
        Node::UnionType(u) => RetainedParamType::Union(
            u.types()
                .iter()
                .map(|t| retained_param_type(&t, code, ctx, enclosing, b))
                .collect(),
        ),
        Node::OptionalType(o) => RetainedParamType::Optional(Box::new(retained_param_type(
            &o.type_(),
            code,
            ctx,
            enclosing,
            b,
        ))),
        Node::IntersectionType(i) => RetainedParamType::Intersection(
            i.types()
                .iter()
                .map(|t| retained_param_type(&t, code, ctx, enclosing, b))
                .collect(),
        ),
        Node::TupleType(t) => RetainedParamType::Tuple(
            t.types()
                .iter()
                .map(|e| retained_param_type(&e, code, ctx, enclosing, b))
                .collect(),
        ),
        Node::ClassSingletonType(t) => match written_ref_ctx(ctx, &t.name()) {
            Some(written) => {
                let stripped = written.strip_prefix("::").unwrap_or(written);
                let name = if ctx.is_some_and(|c| c.root_only) {
                    stripped
                } else {
                    resolve_lexical_name(written, enclosing, b).unwrap_or(stripped)
                };
                RetainedParamType::Singleton(name)
            }
            None => RetainedParamType::Other(node_written_form(node, code)),
        },
        Node::BoolType(_) => RetainedParamType::Bool,
        Node::ProcType(_) => RetainedParamType::Proc(node_written_form(node, code)),
        Node::RecordType(r) => {
            let mut fields = Vec::new();
            for (k, f) in r.all_fields().iter() {
                let key = match &k {
                    Node::Symbol(s) => {
                        rigor_types::ShapeKey::Sym(s.as_str().to_string())
                    }
                    Node::String(s) => {
                        rigor_types::ShapeKey::Str(s.string().as_str().to_string())
                    }
                    _ => {
                        return RetainedParamType::Other(node_written_form(node, code));
                    }
                };
                let Node::RecordFieldType(rf) = f else {
                    return RetainedParamType::Other(node_written_form(node, code));
                };
                fields.push((
                    key,
                    retained_param_type(&rf.type_(), code, ctx, enclosing, b),
                    !rf.required(),
                ));
            }
            RetainedParamType::Record(fields)
        }
        other => RetainedParamType::Other(node_written_form(other, code)),
    }
}

/// A [`RBS::Resolver::TypeNameResolver#resolve`]-shaped lexical resolution
/// for one written class-instance name (the `type_name.class?` arm — the
/// whole name goes through `resolve_namespace0`): HEAD binds innermost-scope
/// outward through `enclosing`, then the root spelling, on `has_type_name? ||
/// aliased_name?`; a bound CLASS/MODULE-ALIAS normalises through its
/// `old_name` target resolved in the ALIAS's own declaration context
/// (`Mutex` ⇒ `Thread::Mutex`); a hit COMMITS to that scope — every tail
/// segment must resolve beneath it (same alias rule) or the name resolves
/// NOTHING. `::`-rooted names take the absolute path (root head only).
/// `None` ⇒ the name stays written.
fn resolve_lexical_name(
    written: &str,
    enclosing: &[&'static str],
    b: &Builder,
) -> Option<&'static str> {
    resolve_lexical_name_in(written, enclosing, &b.known_type_names, &b.class_alias_targets)
}

/// [`resolve_lexical_name`] over an explicit (known, aliases) table pair —
/// the unit-testable core the Builder-wrapping call delegates to.
fn resolve_lexical_name_in(
    written: &str,
    enclosing: &[&'static str],
    known: &HashSet<&'static str>,
    aliases: &HashMap<&'static str, (&'static str, Vec<&'static str>)>,
) -> Option<&'static str> {
    let mut visited: HashSet<String> = HashSet::new();
    resolve_namespace0(written, enclosing, known, aliases, &mut visited).map(|s| intern(&s))
}

/// The non-class arm of `TypeNameResolver#resolve` — for `type`/`interface`
/// leaf names (`foo`, `_Foo`): an EMPTY namespace tries
/// `has_type_name?(scope::name)` innermost→root WITHOUT the alias hit the
/// class arm takes (a `type`/`interface` name never lands on a class alias).
/// `namespace.empty?` ignores a leading `::`, so an absolute miss at the
/// root still takes that walk — but an absolute hit returns the root
/// spelling first and does not walk (`absolute? && has_type_name?`).
/// Class names never reach this arm. A NON-empty namespace resolves through
/// `resolve_namespace0` (aliases chase there), and the leaf must then be
/// declared directly beneath it.
fn resolve_lexical_type_name(
    written: &str,
    enclosing: &[&'static str],
    b: &Builder,
) -> Option<&'static str> {
    let known = &b.known_type_names;
    let aliases = &b.class_alias_targets;
    let body = written.strip_prefix("::").unwrap_or(written);
    match body.rsplit_once("::") {
        None => {
            // `absolute? && has_type_name?` returns the root spelling before
            // any walk. A miss falls through: `namespace.empty?` ignores the
            // leading `::`, so `resolve_type_name` still walks innermost→root
            // (`::id` missing at the root finds `App::id`; `::_Id` finds
            // `App::_Id`). Do not walk before the root hit. Class names do
            // not take this arm — `resolve_namespace0` keeps the
            // absolute-only root lookup, so `::Id` with only `App::Id` stays
            // unresolved.
            if written.starts_with("::") {
                if let Some(hit) = known.get(body).copied() {
                    return Some(hit);
                }
            }
            for scope in enclosing.iter().rev() {
                let cand = format!("{scope}::{body}");
                if known.contains(cand.as_str()) {
                    return Some(intern(&cand));
                }
            }
            known.get(body).copied()
        }
        Some((ns, name)) => {
            let mut visited: HashSet<String> = HashSet::new();
            let ns = format!("{}{ns}", if written.starts_with("::") { "::" } else { "" });
            let resolved = resolve_namespace0(&ns, enclosing, known, aliases, &mut visited)?;
            let cand = format!("{resolved}::{name}");
            known.get(cand.as_str()).copied()
        }
    }
}

/// `TypeNameResolver#resolve_namespace0`: split `head, *tail` — the head
/// binds on `has_type_name? || aliased_name?` (innermost→root, or root only
/// when `::`-rooted) and COMMITS; a bound alias normalises its `old_name` in
/// the alias's own decl context (`head = normalize(...) or return head` —
/// the `or` binds after the assignment, so a failed normalisation makes the
/// whole name fail to resolve); each tail segment must resolve directly
/// beneath (`has_type_name?` — real decls only, `known` holds no alias
/// names — else `aliases.fetch` → `normalize or return m`, a failure that
/// likewise fails the WHOLE name). `visited` is the `normalize_namespace`
/// cycle set: an alias chain back onto an in-progress name answers `false`,
/// which both `or`-clauses read as failure.
fn resolve_namespace0(
    written: &str,
    ctx: &[&'static str],
    known: &HashSet<&'static str>,
    aliases: &HashMap<&'static str, (&'static str, Vec<&'static str>)>,
    visited: &mut HashSet<String>,
) -> Option<String> {
    let (absolute, body) = match written.strip_prefix("::") {
        Some(rest) => (true, rest),
        None => (false, written),
    };
    let mut segs = body.split("::");
    let head = segs.next()?;
    let tail: Vec<&str> = segs.collect();
    // `resolve_head_namespace` — `has_type_name?` via `known` (real decls
    // only; alias names are NOT in it) `||` `aliased_name?` via `aliases`.
    let mut ns: String = if absolute {
        if known.contains(head) || aliases.contains_key(head) {
            head.to_string()
        } else {
            return None;
        }
    } else {
        let mut hit = None;
        for scope in ctx.iter().rev().copied().chain([""]) {
            let cand = if scope.is_empty() {
                head.to_string()
            } else {
                format!("{scope}::{head}")
            };
            if known.contains(cand.as_str()) || aliases.contains_key(cand.as_str()) {
                hit = Some(cand);
                break;
            }
        }
        hit?
    };
    // Head alias: `head = normalize_namespace(head, rhs, ctx) or return head`
    // — `or` binds AFTER the assignment, so a failed normalisation leaves
    // `head` falsy and the WHOLE name fails to resolve; the caller keeps the
    // written spelling, which is what the oracle renders.
    if let Some((rhs, actx)) = aliases.get(ns.as_str()) {
        ns = normalize_alias(&ns, rhs, actx, known, aliases, visited)?;
    }
    // Tail: `namespace::seg` must be declared, or an alias that normalises.
    for seg in tail {
        let cand = format!("{ns}::{seg}");
        if known.contains(cand.as_str()) {
            ns = cand;
            continue;
        }
        match aliases.get(cand.as_str()) {
            Some((rhs, actx)) => match normalize_alias(&cand, rhs, actx, known, aliases, visited) {
                Some(t) => ns = t,
                None => return None,
            },
            None => return None,
        }
    }
    Some(ns)
}

/// `TypeNameResolver#normalize_namespace`: resolve an alias's `old_name`
/// (`rhs`, as WRITTEN — absolute included) in the ALIAS's own declaration
/// context; `visited` guards `class A = A` / `A = B; B = A` cycles, where a
/// re-entry answers `None` (the reference's `false`).
fn normalize_alias(
    name: &str,
    rhs: &str,
    actx: &[&'static str],
    known: &HashSet<&'static str>,
    aliases: &HashMap<&'static str, (&'static str, Vec<&'static str>)>,
    visited: &mut HashSet<String>,
) -> Option<String> {
    if !visited.insert(name.to_string()) {
        return None;
    }
    let r = resolve_namespace0(rhs, actx, known, aliases, visited);
    visited.remove(name);
    r
}

/// The verbatim written form of a type node, sliced from the RBS source `code`
/// by the node's byte range. Falls back to an empty string if the range is out
/// of bounds or not on a UTF-8 boundary (never panics) — the `Other` leaf is a
/// label hint, so a degraded slice is acceptable and never load-bearing here.
fn node_written_form(node: &Node, code: &str) -> String {
    let range = node.location();
    let start = range.start().max(0) as usize;
    let end = range.end().max(0) as usize;
    if start <= end && end <= code.len() {
        code.get(start..end).unwrap_or("").to_string()
    } else {
        String::new()
    }
}

/// The RETURN class of the method's **block-bearing overload** — the overload
/// the reference picks when a block is supplied at the call site
/// (`OverloadSelector` with `block_required: true`). We scan the overloads for
/// one declaring a `block:` clause (`MethodTypeNode::block()`), and resolve ITS
/// function return type:
///
/// - a concrete `ClassInstanceType` (`Hash#filter { } -> ::Hash[K,V]`,
///   `Enumerable#map { } -> ::Array[U]`) ⇒ that class name;
/// - a `self` return (`Array#each { } -> self`, `Kernel#tap { } -> self`) ⇒
///   the [`SELF_RETURN`] sentinel, resolved to the receiver at lookup time.
///
/// Returns `None` (⇒ block form not modeled ⇒ caller stays Dynamic, zero-FP)
/// when no overload has a block, or when the block overload's return is a
/// union (`bool`), bare generic variable, `void`, nilable, or anything else we
/// can't pin to a single concrete class. When MULTIPLE block overloads exist
/// we require them to AGREE on the return (any disagreement ⇒ `None`), matching
/// the conservative discipline of [`method_signature`].
fn block_overload_return(
    md: &ruby_rbs::node::MethodDefinitionNode,
    ctx: Option<&FileSigCtx>,
) -> Option<&'static str> {
    let mut found: Option<Option<&'static str>> = None;
    for overload in md.overloads().iter() {
        let Node::MethodDefinitionOverload(ov) = overload else {
            continue;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            continue;
        };
        // Only the block-bearing overload(s) participate.
        if mt.block().is_none() {
            continue;
        }
        let Node::FunctionType(ft) = mt.type_() else {
            continue;
        };
        let this_ret = match ft.return_type() {
            Node::ClassInstanceType(ci) => member_name(ctx, &ci.name()),
            // A `self` block return (each/tap) ⇒ the receiver's own type.
            Node::SelfType(_) => Some(SELF_RETURN),
            _ => None,
        };
        match found {
            None => found = Some(this_ret),
            Some(prev) if prev != this_ret => return None,
            _ => {}
        }
    }
    found.flatten()
}

/// The RETURN class agreed by the method's **block-free** overloads — the
/// overloads the reference's `OverloadSelector` considers at a call site with NO
/// block (`block_required: false`). The complement of
/// [`block_overload_return`], and the fix for the collection-shape stage-2
/// chain roots: `String#split` and `Dir.glob` both declare a block overload
/// whose return DIVERGES from the block-free one (`self` / `nil` vs
/// `Array[String]`), so [`method_signature`]'s all-overloads-agree collapse
/// drops the return to `None` and a block-free `Dir.glob(...).sort` goes
/// untyped even though the reference types it `Array[String]`.
///
/// Returns `Some(class)` ONLY when
///
/// - the method declares AT LEAST ONE block-bearing overload (otherwise the
///   block-free set IS the full set and this slot can add nothing the flat
///   return already carries — keeping the map empty there makes the delta
///   provably scoped to the divergent-block-overload methods);
/// - at least one block-free overload exists; and
/// - EVERY block-free overload returns the SAME bare concrete
///   `ClassInstanceType`.
///
/// Anything else — a `self`/`instance`/`void`/nilable/union/generic block-free
/// return, or a disagreement between two block-free overloads — yields `None`,
/// i.e. the existing Dynamic decline (zero-FP, the same conservative discipline
/// as [`method_signature`] and [`block_overload_return`]).
fn block_free_overload_return(
    md: &ruby_rbs::node::MethodDefinitionNode,
    ctx: Option<&FileSigCtx>,
) -> Option<&'static str> {
    let mut has_block_overload = false;
    let mut agreed: Option<&'static str> = None;
    let mut seen_block_free = false;
    for overload in md.overloads().iter() {
        let Node::MethodDefinitionOverload(ov) = overload else {
            continue;
        };
        let Node::MethodType(mt) = ov.method_type() else {
            continue;
        };
        if mt.block().is_some() {
            has_block_overload = true;
            continue;
        }
        let Node::FunctionType(ft) = mt.type_() else {
            // An untyped function type (`(?) -> untyped`) is not a concrete
            // class: decline the whole method.
            return None;
        };
        let this_ret = match ft.return_type() {
            Node::ClassInstanceType(ci) => member_name(ctx, &ci.name()),
            _ => None,
        };
        let this_ret = this_ret?;
        match agreed {
            None if !seen_block_free => agreed = Some(this_ret),
            Some(prev) if prev == this_ret => {}
            _ => return None,
        }
        seen_block_free = true;
    }
    if !has_block_overload || !seen_block_free {
        return None;
    }
    agreed
}

/// Intern a `&str` to a `&'static str` by leaking, deduplicated through a
/// process-global set so equal names share one allocation. The core class/method
/// vocabulary is small and bounded, so the leak is negligible and one-time.
fn intern(s: &str) -> &'static str {
    use std::sync::Mutex;
    use std::sync::OnceLock;
    static POOL: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = pool.lock().unwrap();
    if let Some(&existing) = guard.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    guard.insert(leaked);
    leaked
}

#[cfg(test)]
mod embedded_tests;

/// ADR-0042 Slice 1: the new qualified-key registry, alongside-additive to the
/// short-key `classes` map. Guarded (`if idx.knows_class("ERB") { ... }`, mirroring
/// `rbs_class_new_types_to_rbs_instance`'s `knows_class("Pathname")` guard) so
/// these don't false-fail if the embedded/override RBS isn't loadable in the
/// sandbox and `CoreData::load()` falls back to the stub (empty qualified maps).
#[cfg(test)]
mod qualified_registry_tests;

/// S1 (2026-08-08): `qualified_class_has_method` must never witness the absence
/// of a method the reference finds. Two measured causes, both fixed here:
/// inherited methods reached only through the AS-WRITTEN ancestor chain, and
/// methods generated by RBS ATTRIBUTE members (which ingestion dropped
/// entirely). Each row below is a probe from
/// `docs/notes/20260808-qualified-witnessing-probes.md` §7.
#[cfg(test)]
mod qualified_ancestor_soundness_tests;

#[cfg(test)]
mod qualified_singleton_witness_tests;

#[cfg(test)]
mod qualified_singleton_extends_tests;

#[cfg(test)]
mod qualified_instance_method_tests;

#[cfg(test)]
mod qualified_return_lookup_tests;

#[cfg(test)]
mod qualified_project_sig_tests;

/// Issue #169: non-ASCII identifiers via the vendored `ruby-rbs-sys`.
#[cfg(test)]
mod non_ascii_identifier_tests;

/// Issue #159: signature files keyed by Ruby's glob spelling.
#[cfg(test)]
mod glob_spelling_tests;

/// Issue #1510: collection gem dirs skip files below `_`-prefixed directories.
#[cfg(test)]
mod hidden_collection_sig_tests;

#[cfg(test)]
mod overloading_reopen_tests;

/// rigor-rs#1105: superclass-mismatch, duplicated-variable,
/// type-application and unknown-alias definition-build failures.
#[cfg(test)]
mod structural_failure_tests;

/// rigor-rs#1385: definition-build false positives (implicit `Object`
/// overload-only methods, recursive module-alias ancestors, generic interface
/// self-type arity, module superclasses, namespace leaf collisions).
#[cfg(test)]
mod definition_build_fp_tests;

/// Issue #168: project `sig/` `use` directives, the `resolve-type-names`
/// magic comment, and missing-referenced-type stubs — the acceptance rows a
/// hand-built project probes.
#[cfg(test)]
mod use_directive_tests;

#[cfg(test)]
mod collection_shape_stage2_tests;

/// rigor-rs#286: RBS attribute members type their generated methods.
#[cfg(test)]
mod attr_member_type_tests;

/// Issue #1522 (upstream #3597): per-interface declaration provenance.
#[cfg(test)]
mod project_authored_interface_tests;
