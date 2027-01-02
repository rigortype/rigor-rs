//! Upstream v0.4.1 (ADR-119; rigortype/rigor#1594, #1606, #1623, #1631) — the
//! per-file ancestry FACTS whose order or presence the port's direct-statement
//! harvest cannot vouch for.
//!
//! The port's class tables (`Node::ClassDef::{methods, method_visibilities,
//! includes}` and the override index built from them) hold only what a DIRECT
//! statement wrote: a statement of the program, or of the body of a class or
//! module declaration that is itself direct. The reference (since v0.4.1)
//! declines an ancestry-order read wherever something else could reshape the
//! answer, and this census names those things so the port can decline too:
//!
//! * [`AncestryFacts::unpositioned`] — a mixin edge written anywhere but a
//!   direct statement (a conditional, a block, a method, a hook, a `begin`,
//!   a receiver form `X.include(M)`, a `send(:include, M)`, `self.include`, a
//!   computed argument), the reference's `DiscoveryIndex#unpositioned_mixins`
//!   (`MixinAccumulator`). A name the port cannot hold is the WILDCARD `"*"`.
//!   A declaration that is not itself direct (`class C … end if X`, a class
//!   opened inside a block or method) marks none of its body's statements
//!   direct, so its edges are listed and its defs read `possible`.
//! * [`AncestryFacts::possible_methods`] — an instance `def` the port's harvest
//!   did not record (anything but a direct statement or the argument of a
//!   direct visibility modifier). The reference reads such a definer as
//!   `possible` (`Certainty`) and asks past it; the port never sees it, so a
//!   reader must decline on it instead of walking past it to a farther
//!   definer.
//! * [`AncestryFacts::contested_envelopes`] — an instance parameter envelope a
//!   possible contribution contested (`record_method` / `contest_envelope`,
//!   rigor-rs#976). A later certain `def` settles `possible_method?` and does
//!   not clear this. Not stored in [`possible_methods`]: other readers of that
//!   table must not see the contest.
//! * [`AncestryFacts::contested_visibilities`] — a visibility slot that may
//!   not hold: a `def` written after a bare `private`/`protected`/`public`/
//!   `module_function` that is not a direct statement (`VisibilityTable`'s
//!   uncertain toggle), or a named `private :x` that is not a direct
//!   statement.
//! * [`AncestryFacts::dirty_owners`] — an owner defining a mixin hook
//!   (`self.included` & co.) or `method_missing`: `Relevance` never reads its
//!   closure as unable to answer a name.
//! * [`AncestryFacts::hook_owners`] — an owner recording hook evidence beyond
//!   `dirty_owners`: a mixin hook `def` on its INSTANCE side (`def inherited`
//!   & co.) or a literal hook name in a class-body call envelope.
//!   `SingletonHookDecline.records_hook?` counts either side and the
//!   envelope table when asking whether a project module mixed into a core
//!   class opens its surface (rigor-rs#1284).
//! * [`AncestryFacts::def_owners`] — owners with any `def`, so a module that
//!   holds only a hook or only conditional defs still counts as a project
//!   entry on a chain.
//! * [`AncestryFacts::direct_mixins`] — the direct `include` / `prepend`
//!   statements (`true` = prepend), each with its argument GROUP, in
//!   statement order: `include B, A` is not `include B; include A` (Ruby
//!   appends a group's arguments last-first, so the first argument ends up
//!   nearest), and the port's flat `includes` list cannot tell them apart.
//!
//! Owners are lists of CANDIDATE qualified names (a declaration has one; a
//! receiver constant `X.include(M)` has one per enclosing lexical scope,
//! longest first); a consumer applies a fact to every candidate, which only
//! ever declines more.
//!
//! Everything here can only make a reader DECLINE; nothing here makes one fire.

use std::collections::{HashMap, HashSet};

use crate::ruby_prism::{self, Node as PrismNode, Visit};

use super::constant_path;
use super::constant_string;
use super::mixin_marks::{collect_mixin_marks, EnvelopeMark};
use crate::ast::{ConstPathChain, NameTrie};
use crate::object_effects_tables::{
    ARRAY_ITERATORS, HASH_ITERATORS, RECEIVERLESS_ITERATORS, SELF_KEEPING_ITERATORS,
};

/// The name an owner side lists when an edge was written that the port cannot
/// hold (the reference's `MixinAccumulator::WILDCARD`).
pub const WILDCARD: &str = "*";

/// Upstream v0.4.8 (#2991, `MixinAccumulator::UNNAMED`): the name an owner side
/// also lists when such a call mixes in a module the walk cannot name
/// (`include(*MODS)`, `include m`, `include M, h`, a computed `send` that may be
/// a mixin, a hook's `base.include M`) — listed beside [`WILDCARD`] as the
/// reference's `UNNAMED_LIST` (`["*", "?"]`). An order-only taint (`include M;
/// prepend M`, a `Module.new` argument, an edge whose names are all recorded)
/// lists the wildcard alone and opens nothing.
pub const UNNAMED: &str = "?";

/// Which side of an owner's ancestry a mixin edge reshapes: `include` /
/// `prepend` the instance side, `extend` (and `include` inside
/// `class << self`) the singleton side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MixinSide {
    Include,
    Extend,
}

/// Which hook of a module extends the includer with a target — the
/// reference's `[ENVELOPE_HOOK_EXTEND_KIND, target, hook]` third element,
/// plus `:const_get` for an ActiveSupport::Concern's `ClassMethods`
/// (#1592 / #2986).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookExtendKind {
    Included,
    Prepended,
    ConstGet,
}

/// The reference's open-names envelope marks (`DiscoveryIndex`'s
/// `ENVELOPE_OPEN_NAMES_MARK` and its sided twins): a class-body macro or
/// computed definer may define methods whose names the syntax does not spell.
/// `Open` is the sideless Forwardable mark; `Instance` and `Singleton` are the
/// computed `define_method` / `attr_*` side's own marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpenNamesMark {
    Open,
    Instance,
    Singleton,
}

/// One unpositioned mixin note: `owners` (candidate qualified names), the side,
/// and the module names written (or [`WILDCARD`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpositionedMixin {
    pub owners: Vec<String>,
    pub side: MixinSide,
    pub names: Vec<String>,
}

/// One written-order instance-side mixin edge. `owners` is a single
/// `[resolved]` name for declaration-frame and eval-owner edges (the
/// reference files eval receivers as written — `rebound_block_self` sees
/// `default_scope: nil`), and the decl-level lexical candidates for a
/// receiver-form edge (`X.include(M)`), which the ingest resolves to one
/// name via `eval_constant_receiver_prefix`'s file-declared oracle.
/// `names` holds only the constant targets — no [`WILDCARD`] / [`UNNAMED`]
/// markers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenMixin {
    pub owners: Vec<String>,
    pub prepend: bool,
    pub names: Vec<String>,
    /// `true` for a `Self::<constant>` receiver-form call (`X.include(M)`):
    /// `prepend_call_receiver` resolves the receiver against the FILE's
    /// declared names — [`AncestryFacts::declared_names`] — so the ingest
    /// picks the one name `owners` resolves to.
    pub receiver_form: bool,
}

/// See the module docs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AncestryFacts {
    pub unpositioned: Vec<UnpositionedMixin>,
    /// Upstream v0.5.1 (#3698, `MixinAccumulator::BOUND` side): the first
    /// segments of the constant references a lexical `include` / `prepend`
    /// argument was rewritten to by [`MixinConstantArguments`], per owner
    /// candidate list. `ResolutionChain`'s cross-file guard declines an
    /// owner's include side when the project declares a nested name with one
    /// of these last segments (the reference's
    /// `MixinConstantArguments.guard`, `scope_indexer.rb:6822-6824`).
    pub bound_mixins: Vec<(Vec<String>, Vec<String>)>,
    /// Upstream v0.5.1 (#3698): per DIRECT declaration node span, the flat
    /// expanded names of its direct receiverless `include` / `prepend`
    /// statements (the reference's `discovered_includes` for the declaration),
    /// feeding the lowered override index's include table.
    pub direct_mixin_includes: Vec<((usize, usize), Vec<String>)>,
    pub possible_methods: Vec<(String, String)>,
    pub contested_visibilities: Vec<(String, String)>,
    pub dirty_owners: Vec<String>,
    /// Owners recording hook evidence beyond [`Self::dirty_owners`]: a
    /// mixin hook as an INSTANCE `def` (`Relevance::HOOKS` on the instance
    /// side), or a literal hook name in a class-body call envelope
    /// (`define_method(:included)`, `define_singleton_method(:inherited)`,
    /// `singleton_class.define_method(:inherited)`). `dirty_owners` keeps
    /// the singleton `def` side for `Relevance`; `SingletonHookDecline.
    /// records_hook?` counts either side and the envelope table, so the
    /// open-surface `hook_capable` reader also asks this table.
    pub hook_owners: Vec<String>,
    /// Owners with a receiverless instance `def` of a mixin hook (the
    /// extends fold's source: `fold_extends_into_singleton_tables` copies a
    /// module's INSTANCE def nodes onto its extender's singleton, so
    /// `hook_capable` reads them through `extend` too).
    pub instance_hook_def_owners: Vec<String>,
    /// Owners with a receiverless instance `def method_missing` (the
    /// extends fold's `singleton_hook?` source).
    pub instance_method_missing_owners: Vec<String>,
    pub direct_mixins: Vec<(String, bool, Vec<String>)>,
    /// rigor-rs#905 — every instance-side `include`/`prepend` edge the
    /// census records, in write order: `direct_mixins`, the named half of
    /// [`AncestryFacts::unpositioned`], and [`AncestryFacts::receiver_mixins`]
    /// interleaved as written. The reference's `MixinAccumulator` writes all
    /// three into ONE per-owner list (`#write_mixin_targets`), and master's
    /// `discovered_includes` reads that merged order — the three separate
    /// tables above each keep their own order and lose the interleave.
    pub written_mixins: Vec<WrittenMixin>,
    /// `eval_file_declared_names` — every qualified constant name this file
    /// DECLARES, expanded to every enclosing prefix: `class`/`module` decls
    /// (`::`-rooted re-anchor, `self::` tails re-anchor, bare/`self::` names
    /// decline under an unnameable cref — `class <<`, anonymous factory
    /// blocks) and every constant-write target (`=`, `||=`, `&&=`, `+=`,
    /// path writes — `N::X` as written, `self::` under the prefix — and
    /// bare multi-write targets). `def` bodies contribute nothing. Feeds
    /// [`WrittenMixin`]'s receiver-form owner resolution. Prefix-closed, so
    /// a segment trie: a string per prefix cost O(d²) bytes for one depth-d
    /// `class A::…` header (rigor-rs#914).
    pub declared_names: NameTrie,
    /// Owners with any `def` in their body (instance or singleton, recorded or
    /// not) — the reference's `known_user_class?` reads a `def` of either
    /// kind as making a name a project class.
    pub def_owners: Vec<String>,
    /// Owners with a receiverless INSTANCE `def` in their body (recorded or
    /// not, including a conditional or visibility-wrapped def) — the
    /// reference's `discovered_def_nodes` key set the extends fold reads
    /// (`extend_source_defs`), which makes an extender a known project class
    /// (`known_user_class?` through the folded `discovered_methods`).
    pub instance_def_owners: Vec<String>,
    /// Upstream v0.4.8 (#2991, `DiscoveryIndex#extend_reshapes_instance?`):
    /// owners defining a hook `extend` runs on the extended module —
    /// `extended` / `extend_object` on its singleton (`SINGLETON_EXTEND_HOOKS`)
    /// or `included` / `append_features` / `prepended` / `prepend_features` /
    /// `inherited` on its instances (`INSTANCE_EXTEND_HOOKS`) — read against
    /// `discovered_def_nodes` / `discovered_singleton_def_nodes`, the def NODE
    /// tables, not a fold's.
    pub extend_hook_owners: Vec<String>,
    /// Upstream v0.4.2 (#1706 / issue #1697) — the module names of every
    /// receiverless `include` written as a DIRECT program statement: `main.include`,
    /// which mixes into `Object` (the reference's `ObjectMixins::TOPLEVEL_INCLUDE_KEY`
    /// edges). A non-constant argument is [`WILDCARD`]. An `include` in a block, a
    /// method, a conditional, a `send(:include, …)` and a top-level `extend` are not
    /// recorded, exactly as the reference's `toplevel_include_owner` leaves them.
    pub toplevel_includes: Vec<String>,
    /// Upstream v0.4.2 (#1700/#1701, `Environment::RequiredFeatures`): the
    /// gated vendored features (only `"prime"`) this file's TEXT requires,
    /// scanned exactly as the reference's `PATTERN` + `commented?` do — see
    /// [`required_vendored_features`].
    pub required_features: Vec<String>,
    /// Upstream v0.4.6 (#2264 / issue #2174, `RequiredFeatures.features_of`'s
    /// `ANY_FEATURE` scan): the FIRST path segment of every feature this
    /// file's text requires — see [`required_feature_segments`].
    pub required_segments: Vec<String>,
    /// Upstream v0.4.5 (#2086 / issue #1722) — every RECEIVER-form instance
    /// mixin `X.include(M)` / `X.prepend(M)` / `X.send(:include, M)`, wherever
    /// it is written: `(owner candidates, names)`, a non-constant argument as
    /// [`WILDCARD`]. The reference records such an edge (unpositioned) under
    /// the class the receiver names and resolves the names from that OWNER,
    /// not from the call site (probed: `Integer.include(Ext)` inside `module
    /// Foo` with `Foo::Ext` reads as an unknown mixin and silences `1.nope`).
    /// The port keeps its wildcard taint for the order readers and lists the
    /// names here for the set-shaped `call.undefined-method` decline only.
    pub receiver_mixins: Vec<(Vec<String>, Vec<String>)>,
    /// Upstream v0.4.6 (#2094 / #2269) — every SINGLETON-side mixin of an
    /// owner, wherever written: `(owner candidates, names)`, where a
    /// spelling the reference cannot record is [`WILDCARD`] (its
    /// `taint(owner, :extend)`). Named: `X.extend(M)`, a
    /// `X.singleton_class.include(M)` / `X.singleton_class.send(:prepend, M)`
    /// with constant arguments, a class-body `extend M` and its `self.` /
    /// send spellings (v0.4.8 #2995). Wildcard: a non-constant argument, a
    /// `send` spelling on a constant receiver, any `send` / `*_eval` /
    /// computed-name naming call on `X.singleton_class` (or a literal-named
    /// one that is not a direct statement), and `singleton_class.include`
    /// inside `class << self`.
    /// Read only by the set-shaped `call.undefined-method` singleton decline,
    /// so the order readers keep their own taints.
    pub singleton_mixins: Vec<(Vec<String>, Vec<String>)>,
    /// Singleton-side prepends (`class << self; prepend P`, #2998): the same
    /// shape as `singleton_mixins`, separated so the chain places them ahead
    /// of the class object.
    pub singleton_prepends: Vec<(Vec<String>, Vec<String>)>,
    /// Upstream v0.4.6 (#2094, `ObjectMixins.macro_named?`) — `(owner,
    /// name)` for each literal method name (a Symbol / String argument, or a
    /// `def` handed as one) a receiverless or `self.` class-body call that is
    /// not name-neutral passes (`dsl_method :x`, `def_delegators :@t, :x`):
    /// the opaque instance envelope the reference files for it.
    pub macro_names: Vec<(String, String)>,
    /// Upstream v0.4.5 (#2086 / issue #1722) — the reference's
    /// `LexicalMethodSites` singleton-local table for this file.
    pub singleton_locals: super::singleton_locals::SingletonLocals,
    /// Upstream v0.4.6 (#1817 / #2183) — this file's block sites and
    /// definition census for `call.unresolved-toplevel`'s rebinding-block
    /// decline ([`super::rebind_sites`]). Carried here so the AST keeps one
    /// boxed side table.
    pub rebind: super::rebind_sites::RebindFacts,
    /// `(namespace segments, bare name)` of every non-memo constant WRITE
    /// this file makes in a class/module/program body — bare (`X = v`),
    /// qualified (`Foo::X = v`, the constant's own namespace) and rooted
    /// (`::Foo::X = v`) spellings alike; `||=` / `&&=` / op-assign writes
    /// nothing when the name is already defined and counts nowhere. The
    /// namespace is the WRITE SITE'S header chain flattened (a compact
    /// `class Foo::Bar` contributes both its segments), matching the
    /// use-site prefix model [`SourceIndex`]'s shadow gates read. The
    /// reference resolves such a write as the read's VALUE (its
    /// `in_source_constants`), so a nested write shadows the RBS constant
    /// mint for reads its namespace actually covers (rigor-rs#666).
    pub shadow_writes: Vec<(Vec<String>, String)>,
    /// Upstream #2975 / #1592 (`record_hook_extends`) — per module owner,
    /// the modules its `included` / `prepended` hook extends the INCLUDER
    /// with, as written (`def self.included(b); b.extend(ClassMethods)`),
    /// plus a concern's `Owner::ClassMethods` (its `append_features`
    /// const_get, #2986) and an `included do; def self.x` block's
    /// `Owner::<included>` segment (#3005 — Ruby runs that block in the
    /// includer's class body). The WILDCARD marks an extend the census
    /// cannot place (conditional, non-constant, sent, nested), the
    /// reference's `[ENVELOPE_HOOK_EXTEND_OPEN_KIND]`. Each entry carries
    /// the hook it belongs to so a singleton chain draws only the targets
    /// of the hook its edge runs (#1592, #1264).
    pub hook_extends: Vec<(String, HookExtendKind, Vec<String>)>,
    /// The SYNTHETIC modules a concern's blocks define the methods of
    /// (`class_methods do … end` ⇒ `Owner::ClassMethods`, an
    /// `included`/`prepended` block ⇒ `Owner::<hook>`): `(qualified
    /// synthetic owner, def names)` — the reference's
    /// `record_class_methods_block` / `record_hook_block_singleton_defs`,
    /// read in EVERY body of the module (#2997), drawn by an includer
    /// only through the hook edge above.
    pub concern_blocks: Vec<(String, Vec<String>)>,
    /// The non-public `class_methods do … end` defs of a module body, as
    /// `(synthetic owner, method)`: the reference's
    /// `walk_class_methods_visibilities` files them on `Owner::ClassMethods`,
    /// so a private/protected def is withheld by `hidden_hook_definer?`.
    pub concern_block_nonpublic: Vec<(String, String)>,
    /// Singleton-side `def`s the port's harvest did not record (a conditional
    /// or block-written `def self.x`), the reference's possible singleton
    /// slots. A typing read withholds on them.
    pub possible_singletons: Vec<(String, String)>,
    /// `(owner, method)` foreign singleton definers: `def Const.x` written
    /// outside `Const`'s body, `Const.define_singleton_method(:x)`, or a
    /// `Const.singleton_class.class_eval` def — the reference's
    /// `ENVELOPE_OBJECT_SINGLETON_KIND`.
    pub object_singleton_definers: Vec<(String, String)>,
    /// Forwardable delegator calls whose side settles to the owner's
    /// SINGLETON surface: `(qualified owner, literal names)` — the
    /// always-singleton `def_single_*` / `single_delegate` spellings, and
    /// the ambiguous spellings under `extend SingleForwardable` alone or in
    /// `class << self` (rigor-rs#666 review round 2, rigor-rs#813). Open
    /// delegations are not recorded here; they are [`Self::open_names`].
    pub single_forwardable: Vec<(String, Vec<String>)>,
    /// Forwardable delegator calls whose side settles to the owner's INSTANCE
    /// surface: `(qualified owner, literal names)` — the always-instance
    /// `def_instance_*` / `instance_delegate` spellings, and the ambiguous
    /// spellings under `extend Forwardable`, mixed extends, or no extend
    /// (rigor-rs#1310). Open delegations ride [`Self::open_names`].
    pub instance_forwardable: Vec<(String, Vec<String>)>,
    /// Literal member names a `Struct.new` / `Data.define` factory declares on
    /// a named class: `(qualified owner, member names)`. Covers the class
    /// header (`class Foo < Struct.new(:a)`), the constant write
    /// (`Foo = Struct.new(:a)`), and the `Struct::Named` second name of
    /// `Struct.new("Named", :a)` (rigor-rs#1310).
    pub meta_members: Vec<(String, Vec<String>)>,
    /// Qualified owners with a closed literal `Struct.new` / `Data.define`
    /// member layout — the reference's `struct_member_layouts` /
    /// `data_member_layouts` tables, which make their instances member
    /// carriers rather than plain nominals (rigor-rs#1325). A splatted member
    /// list is not a closed layout.
    pub meta_member_layouts: Vec<String>,
    /// Who redefines `nil?` (rigor-rs#1237), for the sides no def-walk table
    /// answers. Instance definers no table records: a Forwardable delegator,
    /// a `Struct`/`Data` member, `send(:define_method, :nil?)`.
    pub nil_instance_definers: Vec<String>,
    /// Owners with a singleton-side `def nil?` — inherited by subclasses.
    /// `def Foo.nil?` counts only inside `Foo`'s own body.
    pub nil_singleton_defs: Vec<String>,
    /// Owners with a non-`def` singleton `nil?` — the owner's alone.
    pub nil_singleton_definers: Vec<String>,
    /// Modules under `extend self` / a bare `module_function`.
    pub self_extends: Vec<String>,
    /// `(qualified owner, mark)` for a macro or computed definer whose
    /// methods no table can enumerate — the reference's open-names envelope
    /// marks. The singleton reader accepts `Open` and `Singleton`.
    pub open_names: Vec<(String, OpenNamesMark)>,
    /// `(owner, method)` instance parameter envelopes a possible contribution
    /// contested (rigor-rs#976). `contest_envelope` only adds: a later certain
    /// `def` does not clear a row. Distinct from [`Self::possible_methods`].
    pub contested_envelopes: Vec<(String, String)>,
    /// Upstream v0.5.1 (rigor#3732/#3769/#3771/#3895/#3567) — the per-owner
    /// envelope marks the class-mixed mark and its discharges read: the
    /// reference's `DiscoveryIndex#discovered_parameter_envelopes` surface,
    /// with `<hook-reach>` and `<value-used>` as reserved owners.
    pub envelopes: Vec<(String, EnvelopeMark)>,
}

/// `RequiredFeatures::VENDORED_DIRS`' keys: the features whose vendored gem
/// signatures the reference loads only when some analysed file requires them.
pub const GATED_FEATURES: &[&str] = &["prime"];

/// The reference's `RequiredFeatures.features_of`: every [`GATED_FEATURES`]
/// entry `source` names in a `require "x"` / `require('x')` /
/// `Kernel.require "x"` (not `obj.require`, not `require_relative`, not a
/// computed name), skipping a match on a whole-line comment. Textual, so a
/// heredoc, `=begin` block or trailing comment counts, as it does upstream.
pub fn required_vendored_features(source: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for feature in GATED_FEATURES {
        if !source.windows(feature.len()).any(|w| w == feature.as_bytes()) {
            continue;
        }
        let word = b"require";
        let mut i = 0;
        let mut found = false;
        while !found && i + word.len() <= source.len() {
            if &source[i..i + word.len()] != word {
                i += 1;
                continue;
            }
            let at = i;
            i += 1;
            // `(?:(?<![\w.$@])|(?<=Kernel\.))` — the reference scans raw bytes
            // (`.b`), where `\w` is ASCII-only: a byte >= 0x80 is NOT a word
            // character (`p 1 # érequire "prime"` still activates, rigor-rs#463).
            let ok_prefix = at == 0 || {
                let b = source[at - 1];
                !(b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'$' || b == b'@')
                    || source[..at].ends_with(b"Kernel.")
            };
            if !ok_prefix {
                continue;
            }
            let mut j = at + word.len();
            while j < source.len() && (source[j] == b' ' || source[j] == b'\t') {
                j += 1;
            }
            if j < source.len() && source[j] == b'(' {
                j += 1;
                while j < source.len() && (source[j] == b' ' || source[j] == b'\t') {
                    j += 1;
                }
            }
            let Some(&q) = source.get(j) else { continue };
            if q != b'"' && q != b'\'' {
                continue;
            }
            let name_end = j + 1 + feature.len();
            if source.get(j + 1..name_end) != Some(feature.as_bytes()) || source.get(name_end) != Some(&q) {
                continue;
            }
            // `commented?`: the line's first non-blank byte is `#`.
            let line_start = source[..at].iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
            let lead = &source[line_start..at];
            let first = lead.iter().find(|b| !b.is_ascii_whitespace());
            if first != Some(&b'#') {
                found = true;
            }
        }
        if found {
            out.push((*feature).to_string());
        }
    }
    out
}

/// Upstream v0.4.6 (#2264 / issue #2174) — the reference's
/// `RequiredFeatures.features_of` `ANY_FEATURE` scan, reduced to each match's
/// first path segment (`"digest/sha2"` → `"digest"`): `require "x"` /
/// `require('x/y')` / `Kernel.require "x"`, the name `[\w-]+(?:/[\w-]+)*`
/// between matching quotes, skipping a match on a whole-line comment. The
/// regex runs over the source's BYTES, so `\w` is ASCII only and a non-ASCII
/// byte before `require` does not block it. The reference then keeps only a
/// segment Ruby ships (`SHIPPED_SEGMENTS`); the reader of this list
/// intersects with a table that already holds only shipped segments.
pub fn required_feature_segments(source: &[u8]) -> Vec<String> {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let name = |b: u8| word(b) || b == b'-';
    let kw = b"require";
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + kw.len() <= source.len() {
        if &source[i..i + kw.len()] != kw {
            i += 1;
            continue;
        }
        let at = i;
        // `(?:(?<![\w.$@])|(?<=Kernel\.))` — the reference scans raw bytes
            // (`.b`), where `\w` is ASCII-only: a byte >= 0x80 is NOT a word
            // character (`p 1 # érequire "prime"` still activates, rigor-rs#463).
        let ok_prefix = at == 0 || {
            let b = source[at - 1];
            !(word(b) || b == b'.' || b == b'$' || b == b'@') || source[..at].ends_with(b"Kernel.")
        };
        if !ok_prefix {
            i += 1;
            continue;
        }
        let mut j = at + kw.len();
        while j < source.len() && (source[j] == b' ' || source[j] == b'\t') {
            j += 1;
        }
        if j < source.len() && source[j] == b'(' {
            j += 1;
            while j < source.len() && (source[j] == b' ' || source[j] == b'\t') {
                j += 1;
            }
        }
        let Some(&q) = source.get(j) else { break };
        if q != b'"' && q != b'\'' {
            i += 1;
            continue;
        }
        let start = j + 1;
        let mut k = start;
        while k < source.len() && name(source[k]) {
            k += 1;
        }
        let first_end = k;
        let mut matched = k > start;
        while matched && source.get(k) == Some(&b'/') {
            let seg = k + 1;
            let mut m = seg;
            while m < source.len() && name(source[m]) {
                m += 1;
            }
            if m == seg {
                matched = false;
            } else {
                k = m;
            }
        }
        if !matched || source.get(k) != Some(&q) {
            i += 1;
            continue;
        }
        // `commented?`: the line's first non-blank byte is `#`.
        let line_start = source[..at].iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
        let first = source[line_start..at].iter().find(|b| !b.is_ascii_whitespace());
        if first != Some(&b'#') {
            let seg = String::from_utf8_lossy(&source[start..first_end]).into_owned();
            if !out.contains(&seg) {
                out.push(seg);
            }
        }
        i = k + 1;
    }
    out
}

/// `ScopeIndexer::NAME_NEUTRAL_MACROS`.
const NAME_NEUTRAL_MACROS: [&str; 13] = [
    "private",
    "public",
    "protected",
    "module_function",
    "private_class_method",
    "public_class_method",
    "private_constant",
    "public_constant",
    "require",
    "require_relative",
    "autoload",
    "autoload_relative",
    // `include` / `prepend` / `extend` take constants, never literal names.
    "include",
];

/// `surface_rewriting_call?`: `SURFACE_EVAL_CALLS`, `SURFACE_NAMING_CALLS`,
/// `SURFACE_SEND_CALLS`, `ATTR_MACROS`, `SURFACE_MIXIN_CALLS` and the
/// `(?:\A|_)(?:include|prepend|extend)(?:_|\z)` helper pattern.
fn surface_rewriting_call(name: &str) -> bool {
    const NAMING: [&str; 5] =
        ["define_method", "define_singleton_method", "alias_method", "remove_method", "undef_method"];
    const ATTR: [&str; 3] = ["attr_reader", "attr_writer", "attr_accessor"];
    EVAL_CALLS.contains(&name)
        || NAMING.contains(&name)
        || SEND_NAMES.contains(&name)
        || ATTR.contains(&name)
        || name.split('_').any(|seg| MIXIN_KINDS.contains(&seg))
}

/// `singleton_class_named_call?`: `alias_method` / `define_method` (first
/// argument), `remove_method` / `attr_*` (every argument), every rewritten
/// argument a literal Symbol or String (a `define_method` body argument
/// aside).
fn singleton_class_named_call(name: &str, args: &[PrismNode<'_>]) -> bool {
    let naming = matches!(
        name,
        "alias_method" | "define_method" | "remove_method" | "attr_reader" | "attr_writer" | "attr_accessor"
    );
    naming
        && !args.is_empty()
        && args.iter().enumerate().all(|(i, a)| {
            (name == "define_method" && i > 0)
                || super::definitions::literal_symbol_or_string_name(a).is_some()
        })
}

const MODIFIERS: [&str; 3] = ["private", "protected", "public"];
const MIXIN_KINDS: [&str; 3] = ["include", "prepend", "extend"];
const SEND_NAMES: [&str; 3] = ["send", "public_send", "__send__"];
const EVAL_CALLS: [&str; 6] =
    ["class_eval", "module_eval", "class_exec", "module_exec", "instance_eval", "instance_exec"];

// Upstream v0.4.8 (#3007, `MainSelfCalls::SELF_KEEPING_ITERATORS`): the core
// iterators whose block runs with the caller's `self`, entered on a literal
// receiver; and `RECEIVERLESS_ITERATORS` (`Kernel#loop`, and `tap` / `then` on
// `main` itself). Generated from `object_effects.yml`.

/// The `MainSelfCalls::CONTROL_FLOW` kinds, listed once as `(predicate,
/// type-specific child walker)` pairs. `main_self_control_flow` decides
/// whether the main-self/class-body descent enters a node at all, and
/// `walk_compact_root` drives the same node's non-descending child walk;
/// a kind present in only one of those hand-written lists either stopped
/// the descent or silently emptied the node's children (rigor-rs#701).
macro_rules! define_main_self_control_flow {
    ($(($as_node:ident, $visit_node:ident)),+ $(,)?) => {
        /// `MainSelfCalls::visit` — the node kinds its descent reaches through: a
        /// call nested only in these keeps `main` as its `self`. Any other node
        /// (`class`, a lambda, a `return`, …) ends the descent.
        fn main_self_control_flow(n: &PrismNode<'_>) -> bool {
            $(
                if n.$as_node().is_some() {
                    return true;
                }
            )+
            false
        }

        /// Drive Prism's per-type child visitor on `n` so [`compact_children`]'s
        /// `visit` sees only the compact (direct) children.
        fn walk_compact_root<'pr>(v: &mut impl Visit<'pr>, n: &PrismNode<'pr>) {
            $(
                if let Some(node) = n.$as_node() {
                    ruby_prism::$visit_node(v, &node);
                    return;
                }
            )+
        }
    };
}

define_main_self_control_flow! {
    (as_statements_node, visit_statements_node),
    (as_begin_node, visit_begin_node),
    (as_rescue_node, visit_rescue_node),
    (as_else_node, visit_else_node),
    (as_ensure_node, visit_ensure_node),
    (as_if_node, visit_if_node),
    (as_unless_node, visit_unless_node),
    (as_case_node, visit_case_node),
    (as_case_match_node, visit_case_match_node),
    (as_when_node, visit_when_node),
    (as_in_node, visit_in_node),
    (as_while_node, visit_while_node),
    (as_until_node, visit_until_node),
    (as_for_node, visit_for_node),
    (as_parentheses_node, visit_parentheses_node),
    (as_and_node, visit_and_node),
    (as_or_node, visit_or_node),
    (as_rescue_modifier_node, visit_rescue_modifier_node),
    (as_local_variable_write_node, visit_local_variable_write_node),
    (as_instance_variable_write_node, visit_instance_variable_write_node),
    (as_global_variable_write_node, visit_global_variable_write_node),
    (as_constant_write_node, visit_constant_write_node),
    (as_multi_write_node, visit_multi_write_node),
    (as_arguments_node, visit_arguments_node),
    (as_array_node, visit_array_node),
}

/// `MainSelfCalls::self_keeping_block?` — the call's block runs with `main`:
/// a self-keeping iterator spelled on a literal receiver
/// (`[1].each { … }`, `3.times { … }`), or a receiverless `tap` / `then` /
/// `loop`.
fn main_self_keeping_block(call: &ruby_prism::CallNode<'_>) -> bool {
    let Some(blk) = call.block() else { return false };
    if blk.as_block_node().is_none() {
        return false;
    }
    let name = constant_string(call.name().as_slice());
    if !SELF_KEEPING_ITERATORS.contains(&name.as_str()) {
        return false;
    }
    match call.receiver() {
        None => RECEIVERLESS_ITERATORS.contains(&name.as_str()),
        Some(r) => main_self_literal(&r),
    }
}

/// `MainSelfCalls::literal` — a `(1..2)` parenthesised range counts as its
/// inner literal when the parentheses hold a single statement.
fn main_self_literal(n: &PrismNode<'_>) -> bool {
    let literal = |m: &PrismNode<'_>| {
        m.as_array_node().is_some()
            || m.as_range_node().is_some()
            || m.as_integer_node().is_some()
    };
    if literal(n) {
        return true;
    }
    let Some(p) = n.as_parentheses_node() else { return false };
    let Some(stmts) = p.body().and_then(|b| b.as_statements_node()) else { return false };
    let body: Vec<PrismNode<'_>> = stmts.body().iter().collect();
    body.len() == 1 && literal(&body[0])
}

/// Direct children of `n`, in visit order.
///
/// Control-flow kinds ([`main_self_control_flow`]) use a type-specific
/// child walk that does not descend: a modifier-`if` chain otherwise
/// re-walked each remaining suffix (rigor-rs#424). Prism's `visit_if_node`
/// (and while/begin) flatten the `StatementsNode` into those children;
/// that is sound here because the wrapper is itself a control-flow kind.
/// Every other kind keeps the depth==1 visitor — `CallNode` / `DefNode`
/// / `ParametersNode` are not on the control-flow list, and emptying
/// them dropped mixin-taint writes inside blocks (`send(m, …)`).
pub(super) fn compact_children<'pr>(n: &PrismNode<'pr>) -> Vec<PrismNode<'pr>> {
    if main_self_control_flow(n) {
        struct Direct<'pr> {
            out: Vec<PrismNode<'pr>>,
        }
        impl<'pr> Visit<'pr> for Direct<'pr> {
            fn visit(&mut self, node: &PrismNode<'pr>) {
                self.out.push(node_copy(node));
            }
        }
        let mut c = Direct { out: Vec::new() };
        walk_compact_root(&mut c, n);
        c.out
    } else {
        compact_children_visit(n)
    }
}

/// Master's depth==1 visitor: walk the whole subtree, keep only the
/// nodes entered at depth 1. Used for kinds [`walk_compact_root`] does
/// not list.
fn compact_children_visit<'pr>(n: &PrismNode<'pr>) -> Vec<PrismNode<'pr>> {
    struct Children<'pr> {
        depth: usize,
        out: Vec<PrismNode<'pr>>,
    }
    impl<'pr> Visit<'pr> for Children<'pr> {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.depth == 1 {
                self.out.push(node);
            }
            self.depth += 1;
        }
        fn visit_branch_node_leave(&mut self) {
            self.depth -= 1;
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.depth == 1 {
                self.out.push(node);
            }
            self.depth += 1;
        }
        fn visit_leaf_node_leave(&mut self) {
            self.depth -= 1;
        }
    }
    let mut c = Children {
        depth: 0,
        out: Vec::new(),
    };
    c.visit(n);
    c.out
}

/// `MainSelfCalls.collect(body)` (upstream v0.4.8 #3007) — the span keys of
/// every call whose `self` is `main` as far as the mixin walk can tell: a
/// top-level statement's call, or one reached through control flow or a
/// value position, or through the body of a top-level `def` / `def self.`,
/// or the block of a self-keeping iterator on a literal receiver. A
/// `def obj.f` or `class` body, a non-entered block and everything under
/// them stay out.
fn collect_main_self_calls(body: &PrismNode<'_>) -> HashSet<(usize, usize)> {
    let mut out = HashSet::new();
    main_self_visit(body, &mut out);
    out
}

fn main_self_visit(n: &PrismNode<'_>, out: &mut HashSet<(usize, usize)>) {
    if let Some(call) = n.as_call_node() {
        out.insert(span_key(n));
        if let Some(r) = call.receiver() {
            main_self_visit(&r, out);
        }
        if let Some(a) = call.arguments() {
            main_self_visit(&a.as_node(), out);
        }
        if main_self_keeping_block(&call) {
            if let Some(b) = call
                .block()
                .and_then(|b| b.as_block_node())
                .and_then(|b| b.body())
            {
                main_self_visit(&b, out);
            }
        }
        return;
    }
    if let Some(def) = n.as_def_node() {
        if def.receiver().is_none_or(|r| r.as_self_node().is_some()) {
            if let Some(b) = def.body() {
                main_self_visit(&b, out);
            }
        }
        return;
    }
    if !main_self_control_flow(n) {
        return;
    }
    for c in compact_children(n) {
        main_self_visit(&c, out);
    }
}
const HOOK_DEFS: [&str; 4] = ["included", "extended", "prepended", "inherited"];
/// `Relevance::HOOKS` — every singleton hook Ruby calls while a module enters
/// another's ancestry.
const ALL_HOOKS: [&str; 7] = [
    "included",
    "extended",
    "prepended",
    "inherited",
    "append_features",
    "extend_object",
    "prepend_features",
];

fn recv_self_in_singleton(node: &ruby_prism::DefNode<'_>, singleton: bool) -> bool {
    singleton && node.receiver().is_some_and(|r| r.as_self_node().is_some())
}

pub(super) fn span_key(n: &PrismNode<'_>) -> (usize, usize) {
    let l = n.location();
    (l.start_offset(), l.end_offset())
}

/// A fresh handle to `n`: the `Node` enum is a plain `{parser, pointer,
/// marker}` triple — POD, no `Drop` and no `Copy`/`Clone` impl — so a bitwise
/// copy is a second handle to the same parse-owned node, exactly what
/// `Node::as_node()` returns for the typed nodes.
pub(super) fn node_copy<'pr>(n: &PrismNode<'pr>) -> PrismNode<'pr> {
    // SAFETY: `Node` is an enum of raw pointers and `PhantomData` only; it
    // owns nothing (the parse result owns the arena), so duplicating it
    // bitwise cannot double-free or alias mutably.
    unsafe { std::ptr::read(n) }
}

/// `opaque_mixin_argument?` — an argument that names no module: not a
/// constant path, and not the `Module.new` argument that keeps its #2975
/// reading (`include Module.new { def helper; end; end }` is positioned).
fn opaque_mixin_argument(a: &PrismNode<'_>) -> bool {
    constant_path::qualified_name(a).unwrap_or_default().is_empty() && !module_new_call(a)
}

/// `module_new_call?` — `Module.new` / `Module.new { … }` (any `new` receiver
/// spelling resolves to the `Module` constant).
fn module_new_call(n: &PrismNode<'_>) -> bool {
    let Some(c) = n.as_call_node() else { return false };
    constant_string(c.name().as_slice()) == "new"
        && c.receiver().is_some_and(|r| {
            constant_path::qualified_name(&r).unwrap_or_default() == "Module"
        })
}

/// `literal_send_name` — the method name a `send` argument spells: a name
/// literal's, or `Some("")` — no mixin's — for an interpolation with a literal
/// part no mixin name contains. `None` when it may spell any name.
fn literal_send_name(n: &PrismNode<'_>) -> Option<String> {
    if let Some(s) = n.as_symbol_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(s) = n.as_string_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    let parts = if let Some(s) = n.as_interpolated_string_node() {
        s.parts().iter().collect::<Vec<_>>()
    } else if let Some(s) = n.as_interpolated_symbol_node() {
        s.parts().iter().collect::<Vec<_>>()
    } else {
        return None;
    };
    let excluded = parts.iter().any(|p| {
        p.as_string_node().is_some_and(|s| {
            let lit = String::from_utf8_lossy(s.unescaped()).into_owned();
            MIXIN_KINDS.iter().all(|k| !k.contains(lit.as_str()))
        })
    });
    if excluded {
        Some(String::new())
    } else {
        None
    }
}

/// `LOCAL_SCOPE_BOUNDARIES` — a nested `def` or declaration opens a scope of
/// its own: its writes never bind the outer local.
fn local_scope_boundary(n: &PrismNode<'_>) -> bool {
    n.as_def_node().is_some()
        || n.as_class_node().is_some()
        || n.as_module_node().is_some()
        || n.as_singleton_class_node().is_some()
}

/// The bare name a parameter / local-variable write / block-local node binds,
/// when it has one — `local_binding?`'s `node.respond_to?(:name)`.
fn binding_name(n: &PrismNode<'_>) -> Option<String> {
    // *ParameterNode (an anonymous `*`, `**` or `&` has none).
    if let Some(x) = n.as_required_parameter_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_optional_parameter_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_rest_parameter_node() {
        return x.name().map(|nm| constant_string(nm.as_slice()));
    }
    if let Some(x) = n.as_required_keyword_parameter_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_optional_keyword_parameter_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_keyword_rest_parameter_node() {
        return x.name().map(|nm| constant_string(nm.as_slice()));
    }
    if let Some(x) = n.as_block_parameter_node() {
        return x.name().map(|nm| constant_string(nm.as_slice()));
    }
    // LocalVariable* (the read is a `local_binding?` early return, not here).
    if let Some(x) = n.as_local_variable_write_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_local_variable_target_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_local_variable_operator_write_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_local_variable_and_write_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    if let Some(x) = n.as_local_variable_or_write_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    // `Prism::BlockLocalVariableNode` — the `|k; shadow|` list's names.
    if let Some(x) = n.as_block_local_variable_node() {
        return Some(constant_string(x.name().as_slice()));
    }
    None
}

/// `local_binding?(node, local)` — a write, pattern target, parameter or
/// block-local named `local`.
fn local_binding(n: &PrismNode<'_>, local: &str) -> bool {
    if n.as_local_variable_read_node().is_some() {
        return false;
    }
    binding_name(n).is_some_and(|name| name == local)
}

/// `local_send_name_literal(node, local)` — `Some(name)` when `node` binds
/// `local` to a name literal, `Err(())` for a binding the walk cannot read,
/// `None` when `node` is no binding of `local`.
fn local_send_name_literal(n: &PrismNode<'_>, local: &str) -> Option<Result<String, ()>> {
    if let Some(w) = n.as_local_variable_write_node() {
        if constant_string(w.name().as_slice()) == local {
            return Some(match literal_send_name(&w.value()) {
                Some(name) => Ok(name),
                None => Err(()),
            });
        }
        return None;
    }
    if local_binding(n, local) {
        return Some(Err(()));
    }
    None
}

/// `iterated_element_names(node, local, scope_nodes)` — the literal names the
/// literal elements of the receiver of an `each` / `each_with_index` / `map`
/// iterator spell, when `node` is such a call whose first block parameter is
/// `local`: `Some(names)`, `Some(err)` when the receiver or an element names
/// nothing readable (`:unknown`), `None` when `node` is not that iterator
/// (#3024).
fn iterated_element_names<'pr>(
    n: &PrismNode<'pr>,
    local: &str,
    scope_nodes: &[PrismNode<'pr>],
) -> Option<Result<Vec<String>, ()>> {
    let elements = iterated_element_source(n, local, scope_nodes)?;
    let Some(elements) = elements else {
        return Some(Err(()));
    };
    let mut names = Vec::with_capacity(elements.len());
    for e in &elements {
        match literal_send_name(e) {
            Some(name) => names.push(name),
            None => return Some(Err(())),
        }
    }
    Some(Ok(names))
}

// `ARRAY_ITERATORS` — the iterators whose first block parameter #3024 reads
// as the elements (`each`, `each_with_index`, `map`), generated from
// `object_effects.yml`.

/// `iterated_element_source(node, local, scope_nodes)` — `Some(Some(elements))`
/// for the literal-element receiver, `Some(None)` (`:unknown`) for an
/// iterator whose receiver names nothing readable, `None` when `node` is not
/// the `[…].each { |local| … }` shape at all.
fn iterated_element_source<'pr>(
    n: &PrismNode<'pr>,
    local: &str,
    scope_nodes: &[PrismNode<'pr>],
) -> Option<Option<Vec<PrismNode<'pr>>>> {
    let call = n.as_call_node()?;
    let name = constant_string(call.name().as_slice());
    if !ARRAY_ITERATORS.contains(&name.as_str()) {
        return None;
    }
    let block = call.block().and_then(|b| b.as_block_node())?;
    if !iterated_first_parameter(&block, local) {
        return None;
    }
    Some(iterated_receiver_elements(&call, scope_nodes))
}

/// `iterated_first_parameter?(block, local)` — the block's first required
/// parameter is `local` and no other parameter binds it.
fn iterated_first_parameter(block: &ruby_prism::BlockNode<'_>, local: &str) -> bool {
    let Some(params) = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())
    else {
        return false;
    };
    let Some(first) = params
        .requireds()
        .iter()
        .next()
        .and_then(|r| r.as_required_parameter_node())
    else {
        return false;
    };
    if constant_string(first.name().as_slice()) != local {
        return false;
    }
    // `Source::NodeWalker.each(parameters)` — every descendant of the
    // ParametersNode — must bind no other `local`.
    !descendants(&params.as_node())
        .iter()
        .any(|p| span_key(p) != span_key(&first.as_node()) && local_binding(p, local))
}

/// `iterated_receiver_elements` — the literal elements of the receiver: an
/// `[…]` literal's, or the elements a plain `KINDS = […]` constant write in
/// scope gives a `ConstantReadNode` receiver. `None` (`:unknown`) otherwise.
fn iterated_receiver_elements<'pr>(
    call: &ruby_prism::CallNode<'pr>,
    scope_nodes: &[PrismNode<'pr>],
) -> Option<Vec<PrismNode<'pr>>> {
    let recv = call.receiver()?;
    if let Some(arr) = recv.as_array_node() {
        return Some(arr.elements().iter().collect());
    }
    let c = recv.as_constant_read_node()?;
    constant_array_elements(&constant_string(c.name().as_slice()), scope_nodes)
}

/// `constant_array_elements(name, nodes)` — the `[…]` elements of the single
/// plain `NAME = […]` write in scope.
fn constant_array_elements<'pr>(name: &str, nodes: &[PrismNode<'pr>]) -> Option<Vec<PrismNode<'pr>>> {
    let mut writes: Vec<PrismNode<'pr>> = Vec::new();
    for n in nodes {
        constant_write_nodes(n, name, &mut writes);
    }
    if writes.len() != 1 {
        return None;
    }
    let value = writes[0].as_constant_write_node()?.value();
    Some(value.as_array_node()?.elements().iter().collect())
}

/// `constant_write_nodes(nodes, name)` — every constant binding of `name`
/// (write / pattern target / op-assignment) below `nodes`, skipping nested
/// scopes (`LOCAL_SCOPE_BOUNDARIES`).
fn constant_write_nodes<'pr>(n: &PrismNode<'pr>, name: &str, out: &mut Vec<PrismNode<'pr>>) {
    if local_scope_boundary(n) {
        return;
    }
    if constant_binding(n, name) {
        out.push(node_copy(n));
    }
    for c in compact_children(n) {
        constant_write_nodes(&c, name, out);
    }
}

/// `constant_binding?(node, name)` — a `Prism::Constant*` node named `name`,
/// minus `ConstantPath*` and `ConstantReadNode`: write, target and
/// op-assignment forms.
fn constant_binding(n: &PrismNode<'_>, name: &str) -> bool {
    if let Some(x) = n.as_constant_write_node() {
        return constant_string(x.name().as_slice()) == name;
    }
    if let Some(x) = n.as_constant_target_node() {
        return constant_string(x.name().as_slice()) == name;
    }
    if let Some(x) = n.as_constant_operator_write_node() {
        return constant_string(x.name().as_slice()) == name;
    }
    if let Some(x) = n.as_constant_and_write_node() {
        return constant_string(x.name().as_slice()) == name;
    }
    if let Some(x) = n.as_constant_or_write_node() {
        return constant_string(x.name().as_slice()) == name;
    }
    false
}

/// Every descendant of `n` in visit order (`Source::NodeWalker.each`).
fn descendants<'pr>(n: &PrismNode<'pr>) -> Vec<PrismNode<'pr>> {
    let mut out = Vec::new();
    for c in compact_children(n) {
        out.push(node_copy(&c));
        out.extend(descendants(&c));
    }
    out
}

/// `iterated_element_children` — the receiver, the arguments and the block's
/// body: everything but the block's parameters (the first is `local` bound to
/// the elements; the rest bind other names).
fn iterated_element_children<'pr>(call: &ruby_prism::CallNode<'pr>) -> Vec<PrismNode<'pr>> {
    let mut out = Vec::new();
    if let Some(r) = call.receiver() {
        out.push(r);
    }
    if let Some(a) = call.arguments() {
        out.push(a.as_node());
    }
    if let Some(b) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) {
        out.push(b);
    }
    out
}

/// `local_send_names` — the names `local`'s writes in `scope` bind it to, or
/// `None` when the argument is not a plain local read, a binding in scope is
/// not a readable literal write, or no write names it at all — any of which
/// leaves the call's name computed. Iterated `local` elements resolve through
/// literal element names (#3024).
fn local_send_names<'pr>(arg: &PrismNode<'pr>, scope: &PrismNode<'pr>) -> Option<Vec<String>> {
    let local = constant_string(arg.as_local_variable_read_node()?.name().as_slice());
    // `root` — a `def` contributes its parameter bindings too; its
    // `compact_child_nodes` are the parameters, the body's statements and the
    // locals written among them.
    let root: Vec<PrismNode<'pr>> = if scope.as_def_node().is_some() {
        compact_children(scope)
    } else {
        vec![node_copy(scope)]
    };
    let mut names = Vec::new();
    if !collect_local_send_names(&root, &local, &mut names, &root) {
        return None;
    }
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

/// `collect_local_send_names` — gathers the literal names `local` is bound to
/// across `nodes`; `false` on a binding or element the walk cannot read.
fn collect_local_send_names<'pr>(
    nodes: &[PrismNode<'pr>],
    local: &str,
    names: &mut Vec<String>,
    scope_nodes: &[PrismNode<'pr>],
) -> bool {
    nodes.iter().all(|n| {
        if local_scope_boundary(n) {
            return true;
        }
        match iterated_element_names(n, local, scope_nodes) {
            Some(Ok(iter_names)) => {
                names.extend(iter_names);
                if let Some(call) = n.as_call_node() {
                    return collect_local_send_names(
                        &iterated_element_children(&call),
                        local,
                        names,
                        scope_nodes,
                    );
                }
                return true;
            }
            Some(Err(())) => return false,
            None => {}
        }
        match local_send_name_literal(n, local) {
            Some(Ok(name)) => names.push(name),
            Some(Err(())) => return false,
            None => {}
        }
        collect_local_send_names(&compact_children(n), local, names, scope_nodes)
    })
}

/// `MainSelfCalls.collect(body, instance_defs: false)` — the `{call => scope
/// node}` map of one class body: every call the body's own `self` answers —
/// a call reached through `main_self_control_flow`, any method call's
/// `{…}` block, and `def self.` bodies (their locals are the scope). Other
/// `def`s open a scope the map does not enter; a lambda, `class`/`module`,
/// `return`, `defined?` or `rescue` body is not descended into.
fn collect_class_body_calls<'pr>(
    body: &PrismNode<'pr>,
) -> std::collections::HashMap<(usize, usize), PrismNode<'pr>> {
    let mut out = std::collections::HashMap::new();
    class_body_visit(body, body, &mut out);
    out
}

fn class_body_visit<'pr>(
    n: &PrismNode<'pr>,
    scope: &PrismNode<'pr>,
    out: &mut std::collections::HashMap<(usize, usize), PrismNode<'pr>>,
) {
    if let Some(call) = n.as_call_node() {
        out.insert(span_key(n), node_copy(scope));
        if let Some(r) = call.receiver() {
            class_body_visit(&r, scope, out);
        }
        if let Some(a) = call.arguments() {
            class_body_visit(&a.as_node(), scope, out);
        }
        // `any_block?` — every method-call block keeps the body's `self` (a
        // `->` lambda is a LambdaNode, not a BlockNode).
        if let Some(b) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) {
            class_body_visit(&b, scope, out);
        }
        return;
    }
    if let Some(def) = n.as_def_node() {
        // `instance_defs: false` — only `def self.` keeps the class's `self`;
        // its locals are the scope.
        if def.receiver().is_some_and(|r| r.as_self_node().is_some()) {
            if let Some(b) = def.body() {
                class_body_visit(&b, n, out);
            }
        }
        return;
    }
    if !main_self_control_flow(n) {
        return;
    }
    for c in compact_children(n) {
        class_body_visit(&c, scope, out);
    }
}

/// One owner frame: the candidate names (`None` = an owner the walk cannot
/// name, which records nothing), whether `self` is the singleton, and the
/// running visibility default's uncertainty.
struct Frame {
    owner: Option<Vec<String>>,
    singleton: bool,
    uncertain: bool,
    /// Whether `self` at this point is a class in the reference's
    /// `RefineSelf` context (`here == RefineSelf::CLASS`): a class body,
    /// `class << …`, a `Class.new`/`Struct.new`/`Data.define` block, or an
    /// eval keeping a class `self`. A literal-target `refine` here is the
    /// class's own DSL (`class_body_refine?`), not `Module#refine`.
    class_self: bool,
    /// Whether this frame's instance side is the reference's
    /// `RefineSelf::CLASS` (`instance == CLASS`), the value
    /// `method_body(parent, false)` gives a `define_method` block's `here`.
    /// Unlike [`Frame::class_self`], `class << self` inside a module has
    /// `class_self == true` but `method_class == false` (the module's
    /// singleton runs on the module, not a class), and a nested `class <<
    /// self` there flips it back through the parent's `class_self`.
    method_class: bool,
    /// Upstream v0.4.6 (#2269 / #2094, `walk_eval_extends_call`): the class
    /// an `instance_eval` / `instance_exec` block's `self` names, where
    /// `owner` stays `None` (its `def`s bind on the singleton). The
    /// reference's extends walk opens that block as the receiver's own body,
    /// exactly as `class_eval`, so `X.instance_eval { extend M }` files `M`
    /// on `X`'s singleton side. Read only by [`Census::self_owner`].
    eval_owner: Option<Vec<String>>,
    /// The walk's `current_class` as ONE string — `self_base` in
    /// `self_anchored_decl_prefix`/`meta_new_child_prefix`: the name a
    /// `self::` header or write target anchors its tail on. Set where the
    /// reference's `current_class` is set — a declaration's qualified name,
    /// an eval receiver's as-written name, a meta-new block's written
    /// cref. `None` (a nil `self_base`) means `self` names no class — an
    /// anonymous or opaque block — where a `self::` path renders
    /// lexically and the cref flag decides its fate.
    self_base: Option<String>,
    /// `singleton_self` for the `self::` RECEIVER arm — `unnameable_self`
    /// in `walk_mixin_call_children`: the block's `self` is opaque
    /// (`define_method`, an anonymous factory, a `self::` receiver under
    /// an opaque rebound), so a `self::` eval receiver inside answers
    /// `OPAQUE_SELF` rather than anchoring. `class <<`/declined bodies
    /// cover the same through `unnameable > 0` with a nil `self_base`.
    opaque: bool,
}

/// Upstream v0.5.1 (#3582/#3583/#3698) — the reference's
/// `MixinConstantArguments` (`mixin_constant_arguments.rb`): a lexical
/// `include` / `prepend` argument that names a constant the call's own body
/// bound earlier to a module reference (or, for a splat, to a frozen array
/// literal of constant references) is rewritten to those references before
/// the walk records the edge. Every condition below mirrors the reference's:
/// the write is a plain `NAME = …` statement of the SAME body ahead of the
/// call, the file writes `NAME` exactly once and passes it to no `const_set` /
/// `remove_const`, the rvalue is a constant reference (or `[A, B].freeze` for
/// `*NAME`), the reference is not `::`-rooted, and no enclosing declaration
/// (or, at top level, statement between the write and the call) declares or
/// writes the rvalue's first segment.
struct MixinConstantArguments<'pr> {
    program: PrismNode<'pr>,
    census: Option<ConstantArgumentCensus>,
    enclosing: Option<HashMap<(usize, usize), Vec<PrismNode<'pr>>>>,
}

#[derive(Default)]
struct ConstantArgumentCensus {
    writes: HashMap<String, usize>,
    edited: HashSet<String>,
    edited_any: bool,
}

impl<'pr> MixinConstantArguments<'pr> {
    fn new(program: PrismNode<'pr>) -> Self {
        Self {
            program,
            census: None,
            enclosing: None,
        }
    }

    /// `expand(call, arguments, body)` — `(Some(written), roots)` when any
    /// argument was rewritten (`written` is the new argument list, which may
    /// be empty for an empty frozen array), `(None, [])` when none was.
    fn expand(
        &mut self,
        call: &PrismNode<'pr>,
        arguments: &[PrismNode<'pr>],
        body: Option<&PrismNode<'pr>>,
    ) -> (Option<Vec<PrismNode<'pr>>>, Vec<String>) {
        let Some(body) = body else {
            return (None, Vec::new());
        };
        let Some(statements) = body.as_statements_node() else {
            return (None, Vec::new());
        };
        let statements: Vec<PrismNode<'pr>> = statements.body().iter().collect();
        let call_key = span_key(call);
        let Some(index) = statements.iter().position(|s| span_key(s) == call_key) else {
            return (None, Vec::new());
        };
        let earlier = &statements[..index];
        let mut expanded: Vec<Option<Vec<PrismNode<'pr>>>> = Vec::with_capacity(arguments.len());
        for argument in arguments {
            expanded.push(self.references(argument, earlier, body));
        }
        if expanded.iter().all(Option::is_none) {
            return (None, Vec::new());
        }
        let mut written: Vec<PrismNode<'pr>> = Vec::new();
        for (references, argument) in expanded.iter().zip(arguments) {
            match references {
                Some(list) => written.extend(list.iter().map(node_copy)),
                None => written.push(node_copy(argument)),
            }
        }
        let mut roots: Vec<String> = Vec::new();
        for reference in expanded.iter().flatten().flatten() {
            let root = root_segment(reference).unwrap_or_default();
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        (Some(written), roots)
    }

    fn references(
        &mut self,
        argument: &PrismNode<'pr>,
        earlier: &[PrismNode<'pr>],
        body: &PrismNode<'pr>,
    ) -> Option<Vec<PrismNode<'pr>>> {
        if let Some(read) = argument.as_constant_read_node() {
            let name = constant_string(read.name().as_slice());
            return self.bound(&name, earlier, body, |rvalue| {
                constant_reference(rvalue).then(|| vec![node_copy(rvalue)])
            });
        }
        let splat = argument.as_splat_node()?;
        let expression = splat.expression()?;
        let read = expression.as_constant_read_node()?;
        let name = constant_string(read.name().as_slice());
        self.bound(&name, earlier, body, frozen_references)
    }

    /// `bound(name, earlier, body)` — the one write of `name` among `earlier`,
    /// when the file writes `name` nowhere else and nothing between the write
    /// and the include (or in an enclosing declaration) rebinds the rvalue's
    /// first segment.
    fn bound<F>(
        &mut self,
        name: &str,
        earlier: &[PrismNode<'pr>],
        body: &PrismNode<'pr>,
        rvalue_answer: F,
    ) -> Option<Vec<PrismNode<'pr>>>
    where
        F: FnOnce(&PrismNode<'pr>) -> Option<Vec<PrismNode<'pr>>>,
    {
        let position = earlier.iter().rposition(|statement| {
            statement
                .as_constant_write_node()
                .is_some_and(|w| constant_string(w.name().as_slice()) == name)
        })?;
        {
            let census = self.census();
            if census.writes.get(name).copied().unwrap_or(0) != 1 {
                return None;
            }
            if census.edited_any || census.edited.contains(name) {
                return None;
            }
        }
        let rvalue = earlier[position].as_constant_write_node()?.value();
        let answer = rvalue_answer(&rvalue)?;
        let mut roots: Vec<String> = Vec::with_capacity(answer.len());
        for reference in &answer {
            roots.push(root_segment(reference)?);
        }
        if self.redirected(&roots, body, &earlier[position + 1..]) {
            return None;
        }
        Some(answer)
    }

    /// `redirected?(roots, body, between)`: a declaration enclosing the
    /// include rebinds a root anywhere in its body, or — for a top-level
    /// include no declaration encloses — a statement between the write and
    /// the include does.
    fn redirected(
        &mut self,
        roots: &[String],
        body: &PrismNode<'pr>,
        between: &[PrismNode<'pr>],
    ) -> bool {
        let declarations = self.enclosing(body);
        if declarations.is_empty() {
            return between.iter().any(|statement| rebinds(statement, roots));
        }
        declarations.iter().any(|declaration| {
            let body = if let Some(c) = declaration.as_class_node() {
                c.body()
            } else {
                declaration.as_module_node().and_then(|m| m.body())
            };
            body.is_some_and(|b| rebinds(&b, roots))
        })
    }

    fn enclosing(&mut self, body: &PrismNode<'pr>) -> &[PrismNode<'pr>] {
        if self.enclosing.is_none() {
            let mut table: HashMap<(usize, usize), Vec<PrismNode<'pr>>> = HashMap::new();
            let mut stack: Vec<PrismNode<'pr>> = Vec::new();
            index_declarations(&self.program, &mut stack, &mut table);
            self.enclosing = Some(table);
        }
        self.enclosing
            .as_ref()
            .and_then(|table| table.get(&span_key(body)))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn census(&mut self) -> &ConstantArgumentCensus {
        if self.census.is_none() {
            let mut census = ConstantArgumentCensus::default();
            scan_constant_argument_census(&self.program, &mut census);
            self.census = Some(census);
        }
        self.census.as_ref().expect("census")
    }
}

fn scan_constant_argument_census(node: &PrismNode<'_>, census: &mut ConstantArgumentCensus) {
    if is_constant_write_node(node) {
        if let Some(segment) = declared_segment(node) {
            *census.writes.entry(segment).or_insert(0) += 1;
        }
    }
    if let Some(call) = node.as_call_node() {
        if let Some(arguments) = constant_edit_arguments(&call) {
            match arguments.first().and_then(constant_edit_name_literal) {
                Some(name) => {
                    census.edited.insert(name);
                }
                None => census.edited_any = true,
            }
        }
    }
    for child in compact_children(node) {
        scan_constant_argument_census(&child, census);
    }
}

/// The arguments a `const_set` / `remove_const` call passes, its own or those
/// of a reflective spelling naming it by a literal; `None` for any other call.
fn constant_edit_arguments<'pr>(
    call: &ruby_prism::CallNode<'pr>,
) -> Option<Vec<PrismNode<'pr>>> {
    let name = constant_string(call.name().as_slice());
    if name == "const_set" || name == "remove_const" {
        return Some(
            call.arguments()
                .map(|a| a.arguments().iter().collect())
                .unwrap_or_default(),
        );
    }
    let (method_name, arguments) = super::mixin_marks::reflective_method_and_arguments(call)?;
    let method_name = method_name?;
    (method_name == "const_set" || method_name == "remove_const").then_some(arguments)
}

fn constant_edit_name_literal(node: &PrismNode<'_>) -> Option<String> {
    if let Some(s) = node.as_symbol_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(s) = node.as_string_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    None
}

fn constant_reference(node: &PrismNode<'_>) -> bool {
    (node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some())
        && constant_path::qualified_name(node).is_some()
}

/// `frozen_references(rvalue)` — the elements of `[A, B].freeze` when every
/// one is a constant reference (an empty one answers an empty list, which the
/// walk reads as a call naming nothing).
fn frozen_references<'pr>(rvalue: &PrismNode<'pr>) -> Option<Vec<PrismNode<'pr>>> {
    let call = rvalue.as_call_node()?;
    if constant_string(call.name().as_slice()) != "freeze" {
        return None;
    }
    let array = call.receiver()?;
    let array = array.as_array_node()?;
    let elements: Vec<PrismNode<'pr>> = array.elements().iter().collect();
    elements.iter().all(constant_reference).then_some(elements)
}

/// The first segment a reference is looked up by, or `None` for a `::`-rooted
/// one (and for `self::` / dynamic bases), which the caller declines.
fn root_segment(reference: &PrismNode<'_>) -> Option<String> {
    if let Some(read) = reference.as_constant_read_node() {
        return Some(constant_string(read.name().as_slice()));
    }
    let chain = ConstPathChain::collect(reference)?;
    let base = chain.base?;
    let read = base.as_constant_read_node()?;
    Some(constant_string(read.name().as_slice()))
}

fn rebinds(node: &PrismNode<'_>, roots: &[String]) -> bool {
    if binder(node) {
        if let Some(segment) = declared_segment(node) {
            if roots.iter().any(|root| root == &segment) {
                return true;
            }
        }
    }
    compact_children(node).iter().any(|child| rebinds(child, roots))
}

fn binder(node: &PrismNode<'_>) -> bool {
    is_constant_write_node(node)
        || node.as_class_node().is_some()
        || node.as_module_node().is_some()
}

fn is_constant_write_node(node: &PrismNode<'_>) -> bool {
    node.as_constant_write_node().is_some()
        || node.as_constant_or_write_node().is_some()
        || node.as_constant_and_write_node().is_some()
        || node.as_constant_operator_write_node().is_some()
        || node.as_constant_target_node().is_some()
        || node.as_constant_path_write_node().is_some()
        || node.as_constant_path_or_write_node().is_some()
        || node.as_constant_path_and_write_node().is_some()
        || node.as_constant_path_operator_write_node().is_some()
        || node.as_constant_path_target_node().is_some()
}

/// The last segment a write or a declaration binds (`declared_segment`).
fn declared_segment(node: &PrismNode<'_>) -> Option<String> {
    if let Some(c) = node.as_class_node() {
        return node_last_segment(&c.constant_path());
    }
    if let Some(m) = node.as_module_node() {
        return node_last_segment(&m.constant_path());
    }
    if let Some(w) = node.as_constant_write_node() {
        return Some(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_constant_or_write_node() {
        return Some(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_constant_and_write_node() {
        return Some(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_constant_operator_write_node() {
        return Some(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_constant_target_node() {
        return Some(constant_string(w.name().as_slice()));
    }
    if let Some(w) = node.as_constant_path_write_node() {
        return node_last_segment(&w.target().as_node());
    }
    if let Some(w) = node.as_constant_path_or_write_node() {
        return node_last_segment(&w.target().as_node());
    }
    if let Some(w) = node.as_constant_path_and_write_node() {
        return node_last_segment(&w.target().as_node());
    }
    if let Some(w) = node.as_constant_path_operator_write_node() {
        return node_last_segment(&w.target().as_node());
    }
    if let Some(t) = node.as_constant_path_target_node() {
        return t.name().map(|n| constant_string(n.as_slice()));
    }
    None
}

fn node_last_segment(node: &PrismNode<'_>) -> Option<String> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(constant_string(read.name().as_slice()));
    }
    if let Some(path) = node.as_constant_path_node() {
        return path.name().map(|n| constant_string(n.as_slice()));
    }
    if let Some(target) = node.as_constant_path_target_node() {
        return target.name().map(|n| constant_string(n.as_slice()));
    }
    None
}

/// `enclosing(body)` — the class and module declarations whose body holds
/// `body`, innermost last, built over the file once.
fn index_declarations<'pr>(
    node: &PrismNode<'pr>,
    stack: &mut Vec<PrismNode<'pr>>,
    table: &mut HashMap<(usize, usize), Vec<PrismNode<'pr>>>,
) {
    let is_declaration = node.as_class_node().is_some() || node.as_module_node().is_some();
    if is_declaration {
        stack.push(node_copy(node));
        let body = if let Some(c) = node.as_class_node() {
            c.body()
        } else {
            node.as_module_node().and_then(|m| m.body())
        };
        if let Some(body) = body {
            table.insert(
                span_key(&body),
                stack.iter().map(node_copy).collect(),
            );
        }
    }
    for child in compact_children(node) {
        index_declarations(&child, stack, table);
    }
    if is_declaration {
        stack.pop();
    }
}

struct Census<'pr> {
    out: AncestryFacts,
    /// The file's program root, kept for [`MixinConstantArguments`]'s one
    /// census / enclosing-declaration build.
    program: PrismNode<'pr>,
    /// `MixinAccumulator#statement_bodies` — `{call span => StatementsNode}`
    /// for each direct-statement call of the program or a direct declaration
    /// body, the body [`MixinConstantArguments#expand`] reads earlier
    /// statements from.
    statement_bodies: HashMap<(usize, usize), PrismNode<'pr>>,
    /// Lazily built on the first direct mixin argument that needs expansion.
    constant_arguments: Option<MixinConstantArguments<'pr>>,
    /// Per enclosing DIRECT declaration node span, the expanded receiverless
    /// include/prepend names collected for [`AncestryFacts::direct_mixin_includes`].
    declaration_frames: Vec<((usize, usize), Vec<String>)>,
    /// The lexical class/module prefix (constant resolution only).
    prefix: Vec<String>,
    frames: Vec<Frame>,
    /// Spans of the DIRECT statements: program statements and statements of
    /// direct declaration bodies.
    direct: HashSet<(usize, usize)>,
    /// Spans of the `def` arguments of a direct visibility modifier
    /// (`private def x`), which the port's harvest records.
    recorded_arg_defs: HashSet<(usize, usize)>,
    /// `def` nesting: inside a method body nothing is recorded but mixin calls.
    in_def: usize,
    /// The parameter names of the enclosing `self.included(base)`-style hooks.
    hook_params: Vec<String>,
    /// Per owner (first candidate), the direct include / prepend targets — a
    /// target written both ways is one body the tables cannot represent.
    direct_includes: std::collections::HashMap<String, (Vec<String>, Vec<String>)>,
    /// Upstream v0.4.8 (#3007, `MixinAccumulator#program_statement?` —
    /// `MainSelfCalls.collect`): the call spans whose `self` is `main`, so a
    /// lexical-self `include` among them is `main.include` (`Object.include`).
    main_self: HashSet<(usize, usize)>,
    /// Upstream v0.4.8 (#3006, `MixinAccumulator#class_bodies`): the class /
    /// module / `class << self` bodies whose calls [`Census::class_body_scope`]
    /// answers for.
    class_bodies: Vec<PrismNode<'pr>>,
    /// `MixinAccumulator#class_body_calls` — `{call span => scope node}` for
    /// each registered body, extended one body per question.
    class_body_calls: std::collections::HashMap<(usize, usize), PrismNode<'pr>>,
    class_bodies_read: usize,
    /// The DECL-LEVEL scan prefix — one entry per enclosing
    /// `class`/`module` keyword (`class M::Sub` contributes `"M::Sub"`), as
    /// the declared-name walk's `qualified_prefix` threads it. Where
    /// [`Census::prefix`] is segment-split for `self.candidates`, this is
    /// the chain `collect_declared_constant_names` and its write arms
    /// read. A `K = Class.new {}` rvalue block enters under `K`.
    decl_prefix: Vec<String>,
    /// The MIXIN walk's `qualified_prefix` — pushed identically to
    /// [`Census::decl_prefix`] but NEVER swapped by a write's rvalue cref:
    /// `Module.nesting` does not rebind in a block, so
    /// `eval_constant_receiver_prefix`'s candidates inside
    /// `K = Class.new {}` still run through the lexical nesting.
    lex_prefix: Vec<String>,
    /// The MIXIN walk's `singleton_cref` — `class <<` bodies and the
    /// bodies of declarations they declined — where bare/`self::`
    /// declarations name nothing. Blocks propagate it unchanged: an
    /// anonymous factory's body keeps the ENCLOSING cref flag (a
    /// `class Y` inside `foo(Class.new {})` still names `Y`).
    unnameable: usize,
    /// The declared-name scan's `unnameable_cref` — `class <<` bodies,
    /// declined bodies, AND anonymous factory blocks (`collect_declared_
    /// anonymous_factory?` marks its block's cref unnameable for the scan
    /// even though the mixin walk keeps it nameable).
    scan_unnameable: usize,
    /// The pair a write's direct meta-new rvalue hands its block — the
    /// scan's `written_prefix` (which [`Census::decl_prefix`] swaps in)
    /// and `meta_new_mixin_owner`, the name the block's `self` answers
    /// ([`Frame::self_base`]). A bare or `self::` write under an
    /// unnameable cref keeps the written prefix but loses the owner;
    /// `visit_call_node` consumes the slot.
    rvalue_cref: Option<(Vec<String>, Option<String>)>,
    /// ORDINARY block nesting depth (a call's block that is neither an
    /// eval-family nor a class-creating block — no frame is pushed for it).
    /// `ModuleFunctionState.extends_self?` is not reached through one.
    ordinary_blocks: usize,
    /// The `included`/`prepended` HOOK bodies currently being walked (one
    /// per nesting level that is such a def), for the named hook-extend
    /// census: the module the hook belongs to and the spans of its body's
    /// DIRECT statements (`placeable_hook_statements` — only a direct
    /// `base.extend(X)` is an edge the tables can place).
    hook_frames: Vec<HookCtx>,
    /// Per owner, the Forwardable modules the walk has met in a bare
    /// `extend` so far (`MixinAccumulator#forwardable_extends`). The state
    /// is keyed by owner, not by lexical declaration: a reopen or an eval
    /// body later in the same file sees the extends written for that owner
    /// earlier in the walk, while another class's extends never contaminate
    /// it. The reference settles an ambiguous delegator to the singleton
    /// side only when the set is exactly `SingleForwardable`.
    forwardable_extends: std::collections::HashMap<String, ForwardableExtends>,
    /// Per declaration: the module-body concern state
    /// (`record_concern_class_methods`) — `None` for a `class` body, a
    /// module's `Some(ConcernCtx)` otherwise.
    concern_stack: Vec<Option<ConcernCtx>>,
    /// Inside a literal-target `refine(Const) { … }` block of a module (or
    /// top level), whose `def`s the reference files in the refinement table
    /// and nowhere else. Hook evidence there must not open the module's
    /// class tables (rigor-rs#1294).
    refine_depth: usize,
    /// Spans of contribution nodes ADR-119 `Certainty` marks possible.
    /// A `record_method` contribution whose span is here contests its
    /// instance envelope. Not [`Self::direct`]: a `begin` without `rescue`,
    /// a certain call's arguments, and a meta-new block body are certain.
    possible_contributions: HashSet<(usize, usize)>,
}

/// One `included`/`prepended` hook body being walked.
struct HookCtx {
    /// The module whose hook this is (qualified).
    owner: String,
    /// Which hook this is (`included` or `prepended`).
    hook: HookExtendKind,
    /// The spans of the hook body's DIRECT statements.
    direct: std::collections::HashSet<(usize, usize)>,
    /// Start offsets of `return` / `next` / `break` statements in the hook
    /// body: an extend after one of them may not run, so the hook is open.
    exits: Vec<usize>,
}

/// Whether one direct statement of a hook body exits early (the reference's
/// `exits_early?`): a `return` always leaves the hook; a `next`/`break` only
/// when not inside a block; a lambda body is not entered.
fn hook_statement_exits_early(node: &PrismNode<'_>, in_block: bool) -> bool {
    struct Finder {
        in_block: bool,
        found: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_return_node(&mut self, _node: &ruby_prism::ReturnNode<'pr>) {
            self.found = true;
        }
        fn visit_next_node(&mut self, _node: &ruby_prism::NextNode<'pr>) {
            if !self.in_block {
                self.found = true;
            }
        }
        fn visit_break_node(&mut self, _node: &ruby_prism::BreakNode<'pr>) {
            if !self.in_block {
                self.found = true;
            }
        }
        fn visit_lambda_node(&mut self, _node: &ruby_prism::LambdaNode<'pr>) {}
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let saved = self.in_block;
            self.in_block = true;
            ruby_prism::visit_block_node(self, node);
            self.in_block = saved;
        }
    }
    if node.as_return_node().is_some() {
        return true;
    }
    if node.as_next_node().is_some() || node.as_break_node().is_some() {
        return !in_block;
    }
    if node.as_lambda_node().is_some() {
        return false;
    }
    let mut finder = Finder {
        in_block,
        found: false,
    };
    finder.visit(node);
    finder.found
}

/// `concern_body?` + the pending `class_methods` blocks of one module
/// body: the `Owner::ClassMethods` const_get edge is recorded only when
/// the body runs `extend ActiveSupport::Concern` (#2986).
#[derive(Default)]
struct ConcernCtx {
    concern: bool,
    class_methods: bool,
    /// Hook extends found in `included do` / `prepended do` blocks, flushed
    /// only when the module body turns out to be a concern.
    pending_hooks: Vec<(HookExtendKind, Vec<String>)>,
}

/// The Forwardable modules a lexical class body has extended so far.
#[derive(Clone, Copy, Default)]
struct ForwardableExtends {
    instance: bool,
    singleton: bool,
}

impl<'pr> Census<'pr> {
    fn frame(&self) -> &Frame {
        self.frames.last().expect("root frame")
    }

    fn owner(&self) -> Option<Vec<String>> {
        self.frame().owner.clone()
    }

    /// The class this frame's `self` names: the declaration/eval owner,
    /// else the `instance_eval` receiver ([`Frame::eval_owner`]) —
    /// `X.instance_eval { include(*MODS) }` opens `X`'s instance side. The
    /// reference's `current_class` carries that receiver through the same
    /// walks; the port splits it into [`Frame::owner`] + [`Frame::eval_owner`]
    /// and re-joins them here.
    fn self_owner(&self) -> Option<Vec<String>> {
        let f = self.frame();
        f.owner.clone().or_else(|| f.eval_owner.clone())
    }

    /// The receiver-less (or `self.`) body calls that redefine `nil?` on the
    /// class object, plus `extend self` / a bare `module_function`.
    fn note_self_nil_definers(&mut self, name: &str, args: &[PrismNode<'_>]) {
        let Some(owner) = self.self_owner().filter(|o| !o.is_empty()) else {
            return;
        };
        let is_nil_q = |a: &PrismNode<'_>| {
            super::definitions::literal_symbol_or_string_name(a).as_deref() == Some("nil?")
        };
        let first = args.first().is_some_and(is_nil_q);
        let any = args.iter().any(is_nil_q);
        let singleton_frame = self.frame().singleton;
        let defines = match name {
            "define_method" | "alias_method" => singleton_frame && first,
            "attr_reader" | "attr_accessor" | "attr" => singleton_frame && any,
            "define_singleton_method" => !singleton_frame && first,
            "mattr_reader" | "mattr_accessor" | "cattr_reader" | "cattr_accessor"
            | "class_attribute" => !singleton_frame && any,
            "module_function" => !singleton_frame && any,
            _ => false,
        };
        if defines {
            self.out.nil_singleton_definers.extend(owner.iter().cloned());
        }
        let extends_self = !singleton_frame
            && ((name == "extend" && args.iter().any(|a| a.as_self_node().is_some()))
                || (name == "module_function" && args.is_empty()));
        if extends_self {
            self.out.self_extends.extend(owner);
        }
    }

    fn is_direct(&self, n: &PrismNode<'_>) -> bool {
        self.in_def == 0 && self.direct.contains(&span_key(n))
    }

    fn mark_direct_body(&mut self, body: Option<&PrismNode<'pr>>) {
        let Some(body) = body else { return };
        let Some(stmts) = body.as_statements_node() else { return };
        let body_node = node_copy(body);
        for s in stmts.body().iter() {
            let key = span_key(&s);
            self.direct.insert(key);
            if s.as_call_node().is_some() {
                self.statement_bodies.insert(key, node_copy(&body_node));
            }
        }
    }

    /// `MixinAccumulator#bound_arguments` — a direct statement call's
    /// arguments with each constant its own body bound earlier rewritten to
    /// its references, plus the first segments of the references written.
    fn expand_mixin_arguments(
        &mut self,
        n: &PrismNode<'pr>,
        args: &[PrismNode<'pr>],
    ) -> (Option<Vec<PrismNode<'pr>>>, Vec<String>) {
        let Some(body) = self.statement_bodies.get(&span_key(n)).map(node_copy) else {
            return (None, Vec::new());
        };
        let program = node_copy(&self.program);
        let helper = self
            .constant_arguments
            .get_or_insert_with(|| MixinConstantArguments::new(program));
        helper.expand(n, args, Some(&body))
    }

    fn unpositioned(&mut self, owners: Vec<String>, side: MixinSide, names: Vec<String>) {
        if owners.is_empty() {
            return;
        }
        self.out.unpositioned.push(UnpositionedMixin { owners, side, names });
    }

    fn wildcard(&mut self, owners: Vec<String>, side: MixinSide) {
        self.unpositioned(owners, side, vec![WILDCARD.to_string()]);
    }

    /// `MixinAccumulator#taint(owner, side, unnamed: true)` — the side's order
    /// AND its module set are unknown: the [`UNNAMED`] marker rides beside the
    /// [`WILDCARD`] exactly as the reference's `UNNAMED_LIST` lists both.
    fn unnamed(&mut self, owners: Vec<String>, side: MixinSide) {
        self.unpositioned(
            owners,
            side,
            vec![WILDCARD.to_string(), UNNAMED.to_string()],
        );
    }

    /// The candidate qualified names a constant `raw` denotes from the current
    /// lexical prefix, longest first.
    fn candidates(&self, raw: &str) -> Vec<String> {
        let raw = raw.strip_prefix("::").unwrap_or(raw);
        let mut out = Vec::new();
        for i in (0..=self.prefix.len()).rev() {
            if i == 0 {
                out.push(raw.to_string());
            } else {
                out.push(format!("{}::{}", self.prefix[..i].join("::"), raw));
            }
        }
        out
    }

    fn qualify(&self, name: &str) -> String {
        if self.prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}::{}", self.prefix.join("::"), name)
        }
    }

    /// `eval_constant_receiver_prefix`'s owner candidates for a receiver
    /// written `raw`: the DECL-level nesting entries (`lex_prefix`,
    /// innermost first), then the bare spelling. A `::`-rooted or
    /// top-level receiver stands alone, and `lexical_prefix.last ==
    /// rendered` — `X.include(M)` inside `class X` — answers the class's
    /// own qualified name.
    fn decl_candidates(&self, raw: &str) -> Vec<String> {
        if self.lex_prefix.is_empty() {
            return vec![raw.to_string()];
        }
        if self.lex_prefix.last().is_some_and(|l| l.as_str() == raw) {
            return vec![self.lex_prefix.join("::")];
        }
        let mut out: Vec<String> = (1..=self.lex_prefix.len())
            .rev()
            .map(|i| format!("{}::{}", self.lex_prefix[..i].join("::"), raw))
            .collect();
        out.push(raw.to_string());
        out
    }

    /// Whether a literal-target `refine` at this position is the reference's
    /// `record_literal_target_refine` arm: a module body's own `refine`, or a
    /// top-level one, never a class body's DSL (`class_body_refine?`).
    fn refine_targets_here(&self) -> bool {
        !self.frame().class_self
    }

    /// The owner an `instance_eval` / `instance_exec` block's receiverless
    /// `def` binds on its singleton side (the reference's `defs_singleton`
    /// in `eval_body_def_context`): `owner` is `None` for such a frame and
    /// `eval_owner` holds the receiver's names.
    fn instance_eval_singleton_owner(&self) -> Option<Vec<String>> {
        let f = self.frame();
        if !f.singleton && f.owner.is_none() {
            f.eval_owner.clone()
        } else {
            None
        }
    }

    /// Record `owner`'s hook evidence unless inside a literal-target refine
    /// body (whose `def`s never reach the class tables).
    fn note_hook_owner(&mut self, owner: &str) {
        if self.refine_depth == 0 && !self.out.hook_owners.iter().any(|o| o == owner) {
            self.out.hook_owners.push(owner.to_string());
        }
    }

    fn note_hook_owners(&mut self, owners: &[String]) {
        if self.refine_depth == 0 {
            for owner in owners {
                self.note_hook_owner(owner);
            }
        }
    }

    /// `qualified_prefix.join("::") + name` for the declared-name scan —
    /// [`Census::decl_prefix`], which a write's rvalue cref swaps, rather
    /// than the segment-split [`Census::prefix`].
    fn decl_qualify(&self, name: &str) -> String {
        if self.decl_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}::{}", self.decl_prefix.join("::"), name)
        }
    }

    /// `add_declared_name` — `qualified` joins [`AncestryFacts::declared_names`]
    /// together with every enclosing prefix of it.
    fn add_declared(&mut self, qualified: &str) {
        insert_declared_prefixes(&mut self.out.declared_names, qualified);
    }

    /// `collect_declared_bare_write` — a bare `X =`/`||=`/`&&=`/`+=` target
    /// lands on the enclosing cref; an unnameable one declines it. `def`
    /// bodies declare nothing the scan reads.
    fn declared_bare_write(&mut self, name: &str) {
        if self.in_def > 0 || self.scan_unnameable > 0 || name.is_empty() {
            return;
        }
        let q = self.decl_qualify(name);
        self.add_declared(&q);
    }

    /// `declared_constant_write_prefix` — a `N::X =` target: `::`-rooted
    /// and ordinary constant bases file AS WRITTEN, a `self::` tail
    /// re-anchors under the enclosing prefix (declined when unnameable),
    /// and a dynamic base (`k::X`) names nothing.
    fn declared_path_write(&mut self, target: &PrismNode<'_>) {
        if self.in_def > 0 {
            return;
        }
        if constant_path::rooted(target) {
            if let Some(n) = constant_path::qualified_name_or_nil(target) {
                self.add_declared(&n);
            }
            return;
        }
        if constant_path::self_anchored(target) {
            if self.scan_unnameable > 0 {
                return;
            }
            let tail = constant_path::qualified_name(target).unwrap_or_default();
            if !tail.is_empty() {
                let q = self.decl_qualify(&tail);
                self.add_declared(&q);
            }
            return;
        }
        if let Some(n) = constant_path::qualified_name_or_nil(target) {
            self.add_declared(&n);
        }
    }

    /// `collect_rvalue_declared_names` — the rvalue of a constant write
    /// walks its `K = Class.new { }` block under the WRITTEN prefix while
    /// every other rvalue keeps the enclosing context. `written_prefix` is
    /// the resolved write prefix (`qp + [K]` for `K =` even under an
    /// unnameable cref, the as-written absolute segments for `N::K =`,
    /// `qp + tail` for `self::N::K =`, the enclosing prefix for a declined
    /// or dynamic target); `self_owner` is `meta_new_mixin_owner`, nil
    /// where the block's `self` names nothing the tables hold.
    fn write_rvalue(
        &mut self,
        written_prefix: Vec<String>,
        self_owner: Option<String>,
        written_name: Option<String>,
        value: &PrismNode<'pr>,
    ) {
        // `meta_new_rvalue`: `Const = Const || <rvalue>` unwraps the guard
        // (only when the guarded name IS the constant written), and a
        // `.freeze` tail unwraps to its receiver — repeatedly.
        let mut v: PrismNode<'pr> = node_copy(value);
        if let Some(or) = v.as_or_node() {
            let right = or.right();
            let guarded = written_name.as_deref().is_some_and(|w| {
                constant_path::qualified_name_or_nil(&or.left()).as_deref() == Some(w)
            });
            if guarded {
                v = right;
            }
        }
        loop {
            let receiver = v.as_call_node().and_then(|call| {
                if constant_string(call.name().as_slice()) == "freeze"
                    && !call.is_safe_navigation()
                    && call.arguments().is_none()
                    && call.block().is_none()
                {
                    call.receiver()
                } else {
                    None
                }
            });
            match receiver {
                Some(r) => v = r,
                None => break,
            }
        }
        if written_name.is_some() {
            let meta_members_open = meta_members_open_factory(&v, true);
            // Upstream v0.4.8 (#2968, `record_meta_members`): a meta-new
            // constant write whose member list splats (`K = Struct.new(*F)`)
            // opens the written class's instance side.
            if meta_members_open {
                let written = written_prefix.join("::");
                if !written.is_empty() {
                    self.out.open_names.push((written, OpenNamesMark::Instance));
                }
                if let Some(named) = meta_factory_named_struct(&v) {
                    self.out.open_names.push((named, OpenNamesMark::Instance));
                }
            }
            // rigor-rs#1310 — the literal member names of `K = Struct.new(:a)` /
            // `K = Data.define(:a)` join the discovered-method table under `K`
            // (and `Struct::Named` for a named Struct), exactly like
            // `record_meta_new_facts` in the reference.
            if self.in_def == 0 {
                if let Some(factory) = resolve_meta_factory_call(&v, true) {
                    let written = written_prefix.join("::");
                    let members = meta_member_names(&factory);
                    if !members.is_empty() {
                        if !written.is_empty() {
                            self.out
                                .meta_members
                                .push((written.clone(), members.clone()));
                            if !meta_members_open {
                                self.out.meta_member_layouts.push(written.clone());
                            }
                        }
                        if let Some(named) = meta_factory_named_struct(&factory) {
                            if named != written {
                                if !meta_members_open {
                                    self.out.meta_member_layouts.push(named.clone());
                                }
                                self.out.meta_members.push((named, members));
                            }
                        }
                    }
                }
            }
        }
        if let Some(call) = v.as_call_node() {
            if meta_new_call(&call) && call.block().is_some_and(|b| b.as_block_node().is_some()) {
                self.rvalue_cref = Some((written_prefix, self_owner));
            }
        }
        self.visit(value);
        // Whether or not the meta-new branch consumed it, the rvalue
        // context ends here — a stale marker must not leak to a later call.
        self.rvalue_cref = None;
    }

    /// The decl prefix a path write's meta-new rvalue block enters under:
    /// `declared_constant_write_prefix` — `::`-rooted and constant bases
    /// give the as-written absolute segments, a `self::` tail re-anchors
    /// under the enclosing prefix (and under an unnameable cref the write
    /// names nothing), a dynamic base keeps the enclosing context.
    fn path_write_cref(&self, target: &PrismNode<'_>) -> Option<Vec<String>> {
        if constant_path::rooted(target) {
            return Some(
                constant_path::qualified_name_or_nil(target)
                    .map(|n| n.split("::").map(str::to_string).collect())
                    .unwrap_or_else(|| self.decl_prefix.clone()),
            );
        }
        if constant_path::self_anchored(target) {
            if self.scan_unnameable > 0 {
                return None;
            }
            let tail = constant_path::qualified_name(target).unwrap_or_default();
            let mut cref = self.decl_prefix.clone();
            cref.extend(tail.split("::").map(str::to_string));
            return Some(cref);
        }
        Some(
            constant_path::qualified_name_or_nil(target)
                .map(|n| n.split("::").map(str::to_string).collect())
                .unwrap_or_else(|| self.decl_prefix.clone()),
        )
    }

    /// `meta_new_mixin_owner` for a BARE `W =` write — under an
    /// unnameable cref (`singleton_cref`) `meta_new_path_target_nameable?`
    /// refuses it, leaving the block's `self` anonymous. `meta_new_child_
    /// prefix` qualifies under the WALK's `qualified_prefix` — the lexical
    /// nesting, which a meta-new rvalue block never rebinds.
    fn bare_write_self_owner(&self, name: &str) -> Option<String> {
        if self.unnameable > 0 {
            return None;
        }
        let mut v = self.lex_prefix.clone();
        v.push(name.to_string());
        Some(v.join("::"))
    }

    /// `meta_new_mixin_owner` / `meta_new_child_prefix` for a `Path::W =`
    /// write — the name the block's `self` answers to. A `self::` target
    /// anchors its tail on the enclosing frame's rebound `self_base`
    /// (nil under an unnameable cref); `::`-rooted targets reset; every
    /// other constant base re-anchors under the enclosing `qualified_`
    /// `prefix` — again the LEXICAL one (`declaration_prefix`), so
    /// `NS::W` inside `Outer = Class.new {}` is `Outer`-sibling, not
    /// `Outer::NS::W`; a dynamic base names nothing.
    fn meta_new_self_owner(&self, target: &PrismNode<'_>) -> Option<String> {
        let tail = constant_path::qualified_name(target).unwrap_or_default();
        if constant_path::self_anchored(target) {
            // A nil `self_base` leaves `meta_new_child_prefix` to
            // `declaration_prefix(qualified_prefix, target)` — the LEXICAL
            // prefix plus the tail, never the scan's rvalue-swapped
            // written prefix.
            return match &self.frame().self_base {
                Some(base) => Some(format!("{base}::{tail}")),
                None if self.unnameable > 0 => None,
                None if self.lex_prefix.is_empty() => Some(tail),
                None => Some(format!("{}::{tail}", self.lex_prefix.join("::"))),
            };
        }
        let render = constant_path::qualified_name_or_nil(target)?;
        if constant_path::rooted(target) || self.lex_prefix.is_empty() {
            Some(render)
        } else {
            Some(format!("{}::{render}", self.lex_prefix.join("::")))
        }
    }

    /// The shared body of the bare-write visitors (`W =`, `||=`, `&&=`,
    /// `+=`): the scan records the write under the enclosing cref and its
    /// rvalue walks under the written prefix. `meta` marks the
    /// `META_CONSTANT_WRITE_NODES` spellings (`=`/`||=`) — `&&=`/`+=`
    /// keep the scan's written prefix but hand the block neither
    /// `meta_new_mixin_owner` nor `meta_constant_write_name`.
    fn bare_write_visit(&mut self, name: String, meta: bool, value: &PrismNode<'pr>) {
        let owner = if meta {
            self.bare_write_self_owner(&name)
        } else {
            None
        };
        self.declared_bare_write(&name);
        let mut cref = self.decl_prefix.clone();
        cref.push(name.clone());
        if meta && nil_member_factory(value) {
            self.out.nil_instance_definers.push(cref.join("::"));
        }
        self.write_rvalue(cref, owner, meta.then_some(name), value);
    }

    /// The shared body of the path-write visitors (`N::W =` and friends):
    /// the write records as written and its rvalue walks under the
    /// written prefix (`prefix || qualified_prefix`). `meta` marks the
    /// `META_CONSTANT_WRITE_NODES` spellings (`=`/`||=`).
    fn path_write_visit(&mut self, target: &PrismNode<'pr>, meta: bool, value: &PrismNode<'pr>) {
        self.declared_path_write(target);
        let written = self
            .path_write_cref(target)
            .unwrap_or_else(|| self.decl_prefix.clone());
        if meta && nil_member_factory(value) {
            self.out.nil_instance_definers.push(written.join("::"));
        }
        let owner = if meta {
            self.meta_new_self_owner(target)
        } else {
            None
        };
        self.write_rvalue(
            written,
            owner,
            meta.then(|| constant_path::qualified_name_or_nil(target)).flatten(),
            value,
        );
    }

    fn hook_receiver(&self, recv: &PrismNode<'_>) -> bool {
        if let Some(lv) = recv.as_local_variable_read_node() {
            let name = constant_string(lv.name().as_slice());
            return self.hook_params.contains(&name);
        }
        if let Some(call) = recv.as_call_node() {
            if call.arguments().is_none() {
                if let Some(r) = call.receiver() {
                    return self.hook_receiver(&r);
                }
            }
        }
        false
    }

    fn declaration(
        &mut self,
        n: &PrismNode<'_>,
        name: String,
        body: Option<PrismNode<'pr>>,
        rooted: bool,
        self_anchored: bool,
        module_body: bool,
    ) {
        let direct = self.is_direct(n);
        if name.is_empty() {
            // An unnameable declaration owns nothing the port can hold.
            let f = Frame {
                owner: None,
                singleton: false,
                uncertain: false,
                class_self: !module_body,
                method_class: !module_body,
                eval_owner: None,
                self_base: None,
                opaque: false,
            };
            self.frames.push(f);
            if let Some(b) = &body {
                self.visit(b);
            }
            self.frames.pop();
            return;
        }
        // `MixinAccumulator#class_body(node.body)` — the body's locals are the
        // scope a computed `send` in it resolves through.
        if let Some(b) = &body {
            self.class_bodies.push(node_copy(b));
        }
        // `self_anchored_decl_prefix`: a `self::` header anchors its tail
        // on `self_base` — the walk's `current_class` (a declaration's
        // qualified name, an eval receiver's as-written name, a meta-new
        // block's written cref) — as ONE prefix element. A nil `self_base`
        // leaves the header to `declaration_prefix`'s lexical render.
        let self_decl: Option<Vec<String>> = if self_anchored {
            self.frame().self_base.clone().map(|base| {
                let mut v = vec![base];
                v.extend(name.split("::").map(str::to_string));
                v
            })
        } else {
            None
        };
        // `unnameable_decl?` (the MIXIN walk's `singleton_cref`): an EMPTY
        // `self_decl` names nothing; a non-empty one re-anchors at a real
        // cref even below an unnameable enclosure; a `::`-rooted header
        // re-anchors at the top level; a bare or `self::` header under an
        // unnameable cref names NOTHING; every other path qualifies
        // lexically.
        let declines = match &self_decl {
            Some(sd) => sd.is_empty(),
            None => {
                !rooted && self.unnameable > 0 && (self_anchored || !name.contains("::"))
            }
        };
        // `declared_constant_path_prefix` (the scan's `unnameable_cref` —
        // set ALSO inside anonymous factory blocks): a bare or `self::`
        // header declines for the scan even where the mixin walk
        // re-anchors it; every other path pushes its as-written decl
        // entry, `self::` threading `qualified_prefix + tail`, `::` reset.
        let declines_scan =
            !rooted && self.scan_unnameable > 0 && (self_anchored || !name.contains("::"));
        let saved_decl_prefix: Option<Option<Vec<String>>> = if declines_scan {
            None
        } else if self_anchored {
            let mut next = self.decl_prefix.clone();
            next.extend(name.split("::").map(str::to_string));
            Some(Some(std::mem::replace(&mut self.decl_prefix, next)))
        } else if rooted {
            Some(Some(std::mem::replace(&mut self.decl_prefix, vec![name.clone()])))
        } else {
            self.decl_prefix.push(name.clone());
            Some(None)
        };
        // `decl_body_context`'s `child_prefix` — the MIXIN walk's
        // `qualified_prefix` — gets `self_decl` where the header anchored a
        // rebound self, `declaration_prefix` otherwise, and a declined
        // body walks under `[]` (`walk_includes_declaration?`): `include`
        // sites inside record nothing and `X.include` resolves against the
        // empty nesting.
        let saved_lex_prefix: Option<Option<Vec<String>>> = if declines {
            Some(Some(std::mem::take(&mut self.lex_prefix)))
        } else if let Some(sd) = &self_decl {
            Some(Some(std::mem::replace(&mut self.lex_prefix, sd.clone())))
        } else if rooted {
            Some(Some(std::mem::replace(&mut self.lex_prefix, vec![name.clone()])))
        } else {
            self.lex_prefix.push(name.clone());
            Some(None)
        };
        if !declines_scan && self.in_def == 0 {
            let joined = self.decl_prefix.join("::");
            self.add_declared(&joined);
        }
        // `child_prefix.join("::")` — the cref the body walks as the
        // reference's `current_class`: `self_decl` where the header
        // anchored a rebound self, the rooted header's own name, the
        // lexical qualification otherwise.
        let qualified = if let Some(sd) = &self_decl {
            sd.join("::")
        } else if rooted {
            name.clone()
        } else {
            self.qualify(&name)
        };
        // A declaration that is not itself direct (`class C … end if X`) marks
        // no statement of its body direct: its edges are listed unpositioned
        // and its defs read `possible`, as the reference reads them.
        if direct {
            self.mark_direct_body(body.as_ref());
        }
        let superclass = n.as_class_node().and_then(|c| c.superclass());
        if !declines {
            if let Some(s) = &superclass {
                if nil_member_factory(s) {
                    self.out.nil_instance_definers.push(qualified.clone());
                }
                // Upstream v0.4.8 (#2968): `class Foo < Struct.new(*F)` opens
                // Foo's instance side (`record_meta_superclass_members`).
                let meta_members_open = meta_members_open_factory(s, false);
                if meta_members_open {
                    self.out
                        .open_names
                        .push((qualified.clone(), OpenNamesMark::Instance));
                }
                // rigor-rs#1310 — `class Foo < Struct.new(:a)` /
                // `class Foo < Data.define(:a)` declares its literal member
                // readers on Foo (`record_meta_superclass_members`).
                if self.in_def == 0 {
                    if let Some(factory) = resolve_meta_factory_call(s, false) {
                        let members = meta_member_names(&factory);
                        if !members.is_empty() {
                            self.out
                                .meta_members
                                .push((qualified.clone(), members.clone()));
                            if !meta_members_open {
                                self.out.meta_member_layouts.push(qualified.clone());
                            }
                            if let Some(named) = meta_factory_named_struct(&factory) {
                                if named != qualified {
                                    if !meta_members_open {
                                        self.out.meta_member_layouts.push(named.clone());
                                    }
                                    self.out.meta_members.push((named, members));
                                }
                            }
                        }
                    }
                }
            }
        }
        let saved_prefix = std::mem::replace(
            &mut self.prefix,
            if declines {
                Vec::new()
            } else {
                qualified.split("::").map(str::to_string).collect()
            },
        );
        let saved_def = std::mem::replace(&mut self.in_def, 0);
        let saved_hooks = std::mem::take(&mut self.hook_params);
        // `walk_includes_declaration?` hands the body `singleton_cref:
        // child_cref` — the flag is `unnameable_decl?` itself: a NAMEABLE
        // header (`class N::Z`, `class ::N`, `class self::Y` under a
        // rebound self) RESETS it, so bare decls and `self::` receivers
        // inside name nothing only under a genuinely declined enclosure.
        let saved_unnameable =
            std::mem::replace(&mut self.unnameable, if declines { 1 } else { 0 });
        // `record_concern_class_methods` reads a MODULE body only; a
        // `class` body's blocks stay out (`return unless ModuleNode`).
        let saved_concern = std::mem::take(&mut self.concern_stack);
        self.concern_stack.push(module_body.then(ConcernCtx::default));
        self.frames.push(Frame {
            owner: if declines { None } else { Some(vec![qualified.clone()]) },
            singleton: false,
            uncertain: false,
            class_self: !module_body,
            method_class: !module_body,
            eval_owner: None,
            self_base: if declines { None } else { Some(qualified.clone()) },
            opaque: false,
        });
        let pushed_direct_frame = direct && body.is_some();
        if pushed_direct_frame {
            self.declaration_frames.push((span_key(n), Vec::new()));
        }
        if let Some(b) = &body {
            self.visit(b);
        }
        if pushed_direct_frame {
            if let Some((span, list)) = self.declaration_frames.pop() {
                if !list.is_empty() {
                    self.out.direct_mixin_includes.push((span, list));
                }
            }
        }
        self.frames.pop();
        self.unnameable = saved_unnameable;
        self.hook_params = saved_hooks;
        self.in_def = saved_def;
        // `concern_body?` decided at the END of the body, order-free: the
        // body ran `extend ActiveSupport::Concern` (wherever it sits) ⇒
        // the `Owner::ClassMethods` const_get edge (#2986's
        // `append_features`) — for ANY concern body, however ClassMethods
        // is defined (`class_methods do` records the block's defs; an
        // explicit nested `module ClassMethods` resolves against its own
        // override entry).
        let ctx = self.concern_stack.pop().flatten();
        if let Some(ctx) = ctx.filter(|c| c.concern) {
            self.out.hook_extends.push((
                qualified.clone(),
                HookExtendKind::ConstGet,
                vec!["ClassMethods".to_string()],
            ));
            for (hook, targets) in ctx.pending_hooks {
                self.out.hook_extends.push((qualified.clone(), hook, targets));
            }
        }
        self.concern_stack = saved_concern;
        self.prefix = saved_prefix;
        match saved_decl_prefix {
            Some(Some(s)) => self.decl_prefix = s,
            Some(None) => {
                self.decl_prefix.pop();
            }
            None => {}
        }
        match saved_lex_prefix {
            Some(Some(s)) => self.lex_prefix = s,
            Some(None) => {
                self.lex_prefix.pop();
            }
            None => {}
        }
    }

    /// `[kind, arguments, via_send]` of a mixin call (the reference's
    /// `mixin_call_view`).
    fn mixin_view(
        &self,
        call: &ruby_prism::CallNode<'pr>,
    ) -> Option<(&'static str, Vec<PrismNode<'pr>>, bool)> {
        let name = constant_string(call.name().as_slice());
        let mut args: Vec<PrismNode<'pr>> =
            call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        if let Some(k) = MIXIN_KINDS.iter().find(|k| **k == name) {
            return Some((k, args, false));
        }
        if !SEND_NAMES.contains(&name.as_str()) {
            return None;
        }
        let first = args.first()?;
        let lit = if let Some(s) = first.as_symbol_node() {
            String::from_utf8_lossy(s.unescaped()).into_owned()
        } else if let Some(s) = first.as_string_node() {
            String::from_utf8_lossy(s.unescaped()).into_owned()
        } else {
            return None;
        };
        let k = MIXIN_KINDS.iter().find(|k| **k == lit)?;
        args.remove(0);
        Some((k, args, true))
    }

    fn record_mixin(&mut self, n: &PrismNode<'pr>, call: &ruby_prism::CallNode<'pr>) {
        let Some((kind, args, via_send)) = self.mixin_view(call) else {
            self.taint_computed_send(n, call);
            return;
        };
        let names: Vec<Option<String>> =
            args.iter().map(constant_path::qualified_name_or_nil).collect();
        let complete = !names.is_empty() && names.iter().all(Option::is_some);
        let names: Vec<String> = names.into_iter().flatten().collect();
        let recv = call.receiver();
        let call_name = constant_string(call.name().as_slice());
        let self_recv = recv.as_ref().is_some_and(|r| r.as_self_node().is_some());
        let lexical_self = recv.is_none() || self_recv;
        // Upstream v0.4.8 `toplevel_include_owner` (#2995 / #3004 / #3007): a
        // lexical-self `include` — every spelling but `public_send`, which
        // cannot reach `main`'s private `include` — that `MainSelfCalls`
        // reaches is `main.include`, filed under the toplevel owner as
        // `Object.include`.
        if lexical_self
            && kind == "include"
            && call_name != "public_send"
            && self.frames.len() == 1
            && self.main_self.contains(&span_key(n))
        {
            // Upstream `instance_mixin_recorded?` writes the constant
            // targets BEFORE the partial-name `note(complete: false)` —
            // `include Mk, h` records `Mk` (so `1.mk` declines). The
            // unnamed half taints only the edge's ORDER — it lives on
            // `unpositioned`, never in the include set, so it suppresses
            // nothing: `2.unknown_thing` still fires, and `helper`'s own
            // `unresolved-toplevel` is not excused by the include
            // (oracle-measured). No WILDCARD is pushed.
            let (expanded, _) = self.expand_mixin_arguments(n, &args);
            let chosen: Vec<String> = match &expanded {
                Some(active) => active
                    .iter()
                    .filter_map(constant_path::qualified_name_or_nil)
                    .collect(),
                None => names.clone(),
            };
            self.out.toplevel_includes.extend(chosen);
            return;
        }
        if lexical_self {
            let singleton = self.frame().singleton;
            let side = match (singleton, kind) {
                (true, "extend") => return,
                (true, _) | (false, "extend") => MixinSide::Extend,
                _ => MixinSide::Include,
            };
            let owner = self.self_owner();
            let mut bound_roots: Vec<String> = Vec::new();
            // `self` as an argument names the owner itself. Upstream v0.4.8
            // `singleton_mixin_recorded?` + `record_extend_targets` (#2995):
            // a lexical-self call in ANY spelling records its constant
            // targets AND maps `self` to the owner, so `extend self` /
            // `extend self, N` are fully recorded — not an UNNAMED argument
            // (#1264). An argument the walk cannot name leaves them UNNAMED
            // — the port's WILDCARD, plus `?` whenever the argument list is
            // not fully named (`record_extend_targets`'s
            // `note(complete: false)` → `taint(unnamed: true)`).
            let (names, complete) = if side == MixinSide::Extend {
                let targets: Vec<Option<String>> = args
                    .iter()
                    .map(|a| {
                        if a.as_self_node().is_some() {
                            owner.as_ref().and_then(|o| o.first().cloned())
                        } else {
                            constant_path::qualified_name_or_nil(a)
                        }
                    })
                    .collect();
                let complete = !targets.is_empty() && targets.iter().all(Option::is_some);
                let names: Vec<String> = targets.into_iter().flatten().collect();
                if let Some(owner) = owner.clone() {
                    let mut listed = names.clone();
                    if !complete {
                        listed.push(WILDCARD.to_string());
                        if !args.is_empty() {
                            listed.push(UNNAMED.to_string());
                        }
                    }
                    if singleton && kind == "prepend" {
                        self.out.singleton_prepends.push((owner.clone(), listed.clone()));
                    }
                    self.out.singleton_mixins.push((owner, listed));
                }
                (names, complete)
            } else {
                // Issues #3582/#3583/#3698 — a lexical `include` / `prepend`
                // reads its constant arguments through the body's earlier
                // constant writes (`MixinAccumulator#bound_arguments`).
                let (expanded, roots) = self.expand_mixin_arguments(n, &args);
                bound_roots = roots;
                let active: &[PrismNode<'pr>] = match &expanded {
                    Some(written) => written,
                    None => &args,
                };
                if side == MixinSide::Include && self.is_direct(n) {
                    if let Some((_, list)) = self.declaration_frames.last_mut() {
                        list.extend(active.iter().filter_map(constant_path::qualified_name));
                    }
                }
                let targets: Vec<Option<String>> =
                    active.iter().map(constant_path::qualified_name_or_nil).collect();
                let complete = !targets.is_empty() && targets.iter().all(Option::is_some);
                let names: Vec<String> = targets.into_iter().flatten().collect();
                (names, complete)
            };
            let Some(owner) = owner else { return };
            // Upstream v0.4.8 `instance_mixin_recorded?` (#2995): a
            // lexical-self call — a bare `include M`, `self.include M`, or a
            // `send` / `public_send` / `__send__` spelling — records its
            // constant targets wherever it is written; a call naming none
            // taints the side, a partially named one records what it can and
            // taints the rest (UNNAMED, the port's `?`).
            if names.is_empty() {
                // `taint_unrecorded_mixin`: a lexical `self` is never a hook
                // parameter or `singleton_class`, so `unnamed` is `opaque` on
                // either side — an argument that names no module
                // (`opaque_mixin_argument?`: not a constant, and not the
                // `Module.new` argument that keeps its #2975 reading).
                if args.iter().any(|a| opaque_mixin_argument(a)) {
                    self.unnamed(owner, side);
                } else {
                    self.wildcard(owner, side);
                }
                return;
            }
            if self.is_direct(n) {
                if !singleton && kind != "extend" {
                    let key = owner[0].clone();
                    let entry = self.direct_includes.entry(key.clone()).or_default();
                    let (mine, other) = if kind == "prepend" {
                        (&mut entry.1, &entry.0)
                    } else {
                        (&mut entry.0, &entry.1)
                    };
                    let clash = names.iter().any(|t| other.contains(t));
                    mine.extend(names.iter().cloned());
                    if clash {
                        self.wildcard(owner.clone(), MixinSide::Include);
                    }
                    self.out.direct_mixins.push((key.clone(), kind == "prepend", names.clone()));
                    self.out.written_mixins.push(WrittenMixin {
                        owners: vec![key],
                        prepend: kind == "prepend",
                        names: names.clone(),
                        receiver_form: false,
                    });
                }
            } else {
                if side == MixinSide::Include {
                    // `eval_receiver_self` answers the receiver's rendered
                    // name AS WRITTEN for the mixin census (`default_scope`
                    // is nil there) — the owner an eval block writes under.
                    // A declaration frame's `self` owner is already the
                    // single `vec![qualified]`; both are the LAST candidate.
                    self.out.written_mixins.push(WrittenMixin {
                        owners: vec![owner.last().expect("owner candidates").clone()],
                        prepend: kind == "prepend",
                        names: names.clone(),
                        receiver_form: false,
                    });
                }
                self.unpositioned(owner.clone(), side, names);
            }
            if !bound_roots.is_empty() && side == MixinSide::Include {
                // `MixinAccumulator#bind` — the first segments of the
                // references written, for the cross-file guard.
                self.out.bound_mixins.push((owner.clone(), bound_roots));
            }
            if !complete {
                // `note(complete: false)` → `taint(unnamed: true)`: the
                // recorded names' neighbour is a module no name spells.
                self.unnamed(owner, side);
            }
            return;
        }
        let recv = recv.expect("receiver");
        if let Some(sc) = recv.as_call_node() {
            let sc_name = constant_string(sc.name().as_slice());
            let plain = sc.receiver().is_none_or(|r| r.as_self_node().is_some());
            if sc_name == "singleton_class" && sc.arguments().is_none() && plain {
                if let Some(owner) = self.self_owner() {
                    // `unnamed_singleton_include?` / `taint_unrecorded_mixin`:
                    // an argument that names no module leaves the singleton
                    // SET unknown (`singleton_class.include(*MODS)`), but only
                    // when the outer call is itself `include` / `prepend`.
                    // The `send` / `public_send` / `__send__` spelling
                    // (`singleton_class.send(:include, self)`) names neither,
                    // so it taints the order alone — WILDCARD without
                    // UNNAMED (#1283).
                    let direct_include = call_name == "include" || call_name == "prepend";
                    if direct_include && args.iter().any(|a| opaque_mixin_argument(a)) {
                        self.unnamed(owner, MixinSide::Extend);
                    } else {
                        self.wildcard(owner, MixinSide::Extend);
                    }
                }
                return;
            }
        }
        if let Some(raw) = constant_path::qualified_name_or_nil(&recv) {
            let side = if kind == "extend" { MixinSide::Extend } else { MixinSide::Include };
            let owners = self.candidates(&raw);
            // The side's UNNAMED taint: an argument the walk cannot name
            // (`include M, h` — `note(complete: false)`, or `include(*M)` /
            // `include m` — `taint_unrecorded_mixin`'s `opaque`).
            let set_unknown =
                args.iter().any(|a| opaque_mixin_argument(a)) || (!complete && !names.is_empty());
            if kind == "extend" {
                // `receiver_extend_recorded?`: a constant receiver's `send`
                // spelling stays a taint (the reference records named targets
                // only on the lexical `self`, #2995), and a `self` argument
                // taints too.
                let mut listed = if via_send || args.iter().any(|a| a.as_self_node().is_some()) {
                    Vec::new()
                } else {
                    names.clone()
                };
                if via_send || !complete || args.iter().any(|a| a.as_self_node().is_some()) {
                    listed.push(WILDCARD.to_string());
                    if set_unknown {
                        listed.push(UNNAMED.to_string());
                    }
                }
                self.out.singleton_mixins.push((owners.clone(), listed));
            }
            if kind != "extend" && !args.is_empty() {
                let mut listed = names.clone();
                if !complete {
                    listed.push(WILDCARD.to_string());
                    if set_unknown {
                        listed.push(UNNAMED.to_string());
                    }
                }
                // `eval_constant_receiver_prefix`: a `::`-rooted receiver
                // files as written; otherwise the owner resolves through
                // the DECL-level nesting candidates.
                let written_owners = if constant_path::rooted(&recv) {
                    vec![raw.clone()]
                } else {
                    self.decl_candidates(&raw)
                };
                self.out.written_mixins.push(WrittenMixin {
                    owners: written_owners,
                    prepend: kind == "prepend",
                    names: names.clone(),
                    receiver_form: true,
                });
                self.out.receiver_mixins.push((owners.clone(), listed));
            }
            if set_unknown {
                self.unnamed(owners, side);
            } else {
                self.wildcard(owners, side);
            }
            return;
        }
        if self.hook_receiver(&recv) {
            if let Some(owner) = self.self_owner() {
                // `taint_unrecorded_mixin` — `unnamed` on the instance side
                // reads `kind ∈ {include, prepend}` AND a receiver that is not
                // a `singleton_class` call AND (`hook_parameter_receiver?` —
                // the BARE local, not the chain — or an opaque argument);
                // the extend side's is `opaque && !hook_parameter_receiver?`.
                // A chained receiver (`base.singleton_class`, `base.class`)
                // still taints both sides — `hook_receiver?` — but keeps the
                // side it is not opaque to order-only.
                let sc_eval = recv
                    .as_call_node()
                    .is_some_and(|c| constant_string(c.name().as_slice()) == "singleton_class");
                let hook_param = self.hook_parameter_receiver(&recv);
                let opaque = args.iter().any(|a| opaque_mixin_argument(a));
                if kind != "extend" && !sc_eval && (hook_param || opaque) {
                    self.unnamed(owner.clone(), MixinSide::Include);
                } else {
                    self.wildcard(owner.clone(), MixinSide::Include);
                }
                if opaque && !hook_param {
                    self.unnamed(owner, MixinSide::Extend);
                } else {
                    self.wildcard(owner, MixinSide::Extend);
                }
            }
        }
    }

    /// `hook_parameter_receiver?` — the receiver IS a hook parameter (`base`
    /// in `def self.included(base)`), as distinct from `hook_receiver?` which
    /// also follows a no-argument call chain off one (`base.singleton_class`,
    /// `base.class`).
    fn hook_parameter_receiver(&self, recv: &PrismNode<'_>) -> bool {
        recv.as_local_variable_read_node()
            .is_some_and(|lv| self.hook_params.contains(&constant_string(lv.name().as_slice())))
    }

    /// Upstream v0.4.8 (#3006, `taint_computed_mixin_send` +
    /// `taint_computed_hook_send`): a receiverless or `self.` `send` /
    /// `public_send` / `__send__` written in a class body (or a hook's
    /// `base.send`) whose name is computed and which passes at least one
    /// further argument may be a mixin call the walk cannot record — it lists
    /// the [`UNNAMED`] marker on the side(s) the name may reach. A name bound
    /// only to non-mixin literals in the call's class-body scope taints
    /// nothing ([`local_send_names`]).
    fn taint_computed_send(&mut self, n: &PrismNode<'pr>, call: &ruby_prism::CallNode<'pr>) {
        // `computed_send_name`: a `send`-family call on the lexical `self` or
        // a hook parameter, with a non-literal first argument and at least one
        // further argument.
        let call_name = constant_string(call.name().as_slice());
        if !SEND_NAMES.contains(&call_name.as_str()) {
            return;
        }
        let recv = call.receiver();
        let lexical_self = recv.is_none() || recv.as_ref().is_some_and(|r| r.as_self_node().is_some());
        // `computed_send_name` accepts the hook PARAMETER — the bare local —
        // not `hook_receiver?`'s call chain: `base.singleton_class.send(m, M)`
        // names nothing mixin.
        let hook = recv.as_ref().is_some_and(|r| self.hook_parameter_receiver(r));
        if !lexical_self && !hook {
            return;
        }
        let args: Vec<PrismNode> =
            call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        if args.len() < 2 || literal_send_name(&args[0]).is_some() {
            return;
        }
        // `current_class` — the owner the walk names for the call's `self`:
        // [`Census::self_owner`], the declaration/eval owner or the
        // `instance_eval` receiver — none for `class << obj` or an ownerless
        // frame.
        let in_singleton = self.frame().singleton;
        let owner = self.self_owner();
        let Some(owner) = owner else { return };
        let scope = self.class_body_scope(n);
        if scope.is_none() && !hook {
            return;
        }
        let names = scope.and_then(|s| local_send_names(&args[0], &s));
        if hook {
            // `taint_computed_hook_send`: no taint when the name resolves and
            // none of its literals is a mixin kind; the include side marks
            // UNNAMED only when the name may be `include` or `prepend`.
            if names.as_ref().is_some_and(|ns| !ns.iter().any(|l| MIXIN_KINDS.contains(&l.as_str()))) {
                return;
            }
            let instance =
                names.as_ref().is_none_or(|ns| ns.iter().any(|l| l == "include" || l == "prepend"));
            self.wildcard(owner.clone(), MixinSide::Extend);
            if instance {
                self.unnamed(owner, MixinSide::Include);
            } else {
                self.wildcard(owner, MixinSide::Include);
            }
            return;
        }
        // `names` nil — the argument may spell any name — taints every side
        // the name may reach; a resolved name list taints only the kinds it
        // spells. The include walk reads `{include, prepend}` on `:include`;
        // the extend walk reads `{extend}` on `:extend`, and inside
        // `class << self` — where a computed `include` / `prepend` is the
        // singleton mixin — `{include, prepend}` on `:extend` alone.
        let may = |kinds: &[&str]| -> bool {
            names.as_ref().is_none_or(|ns| ns.iter().any(|l| kinds.contains(&l.as_str())))
        };
        if in_singleton {
            if may(&["include", "prepend"]) {
                self.unnamed(owner, MixinSide::Extend);
            }
        } else {
            if may(&["include", "prepend"]) {
                self.unnamed(owner.clone(), MixinSide::Include);
            }
            if may(&["extend"]) {
                self.unnamed(owner, MixinSide::Extend);
            }
        }
    }

    /// `MixinAccumulator#class_body_scope` — the node whose locals a call
    /// written in a registered class body reads (the body itself, or the
    /// `def self.` it sits in), or `None` when the call is not one whose
    /// `self` is that body's class as far as [`collect_class_body_calls`] can
    /// tell. Collected lazily, a body at a time, exactly as the accumulator
    /// extends its map on the first question.
    fn class_body_scope(&mut self, n: &PrismNode<'pr>) -> Option<PrismNode<'pr>> {
        while self.class_bodies_read < self.class_bodies.len() {
            let body = node_copy(&self.class_bodies[self.class_bodies_read]);
            for (key, scope) in collect_class_body_calls(&body) {
                self.class_body_calls.insert(key, scope);
            }
            self.class_bodies_read += 1;
        }
        self.class_body_calls.get(&span_key(n)).map(node_copy)
    }

    /// `taint_opaque_eval`'s `block_mixes_into_self?` — a receiverless or
    /// `self.` `include` / `prepend` (or its `send` spelling) anywhere in
    /// `node`, which may mix into the class the block's `self` is.
    fn block_mixes_into_self(&self, n: &PrismNode<'_>) -> bool {
        struct Finder<'a, 'pr> {
            census: &'a Census<'pr>,
            found: bool,
        }
        impl<'pr> Visit<'pr> for Finder<'_, 'pr> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                let lexical_self =
                    node.receiver().is_none_or(|r| r.as_self_node().is_some());
                if lexical_self
                    && self
                        .census
                        .mixin_view(node)
                        .is_some_and(|(k, _, _)| k == "include" || k == "prepend")
                {
                    self.found = true;
                    return;
                }
                ruby_prism::visit_call_node(self, node);
            }
        }
        let mut f = Finder { census: self, found: false };
        f.visit(n);
        f.found
    }

    /// Upstream v0.4.6 (#2269, `singleton_class_rewrite_tainted?` +
    /// `singleton_class_include_recorded?`): a surface-rewriting call on
    /// `singleton_class` (bare, `self.` or a constant's) records the owner's
    /// singleton side — named for a constant-argument `include` / `prepend`,
    /// nothing for a literal-named naming call written as a direct statement,
    /// the wildcard otherwise.
    fn record_singleton_class_rewrite(&mut self, n: &PrismNode<'_>, call: &ruby_prism::CallNode<'_>) {
        let Some(recv) = call.receiver() else { return };
        let Some(sc) = recv.as_call_node() else { return };
        if constant_string(sc.name().as_slice()) != "singleton_class" || sc.arguments().is_some() {
            return;
        }
        let name = constant_string(call.name().as_slice());
        if !surface_rewriting_call(&name) {
            return;
        }
        let object = sc.receiver();
        let lexical_self = object.as_ref().is_none_or(|o| o.as_self_node().is_some());
        let owner = if lexical_self {
            self.self_owner()
        } else {
            object
                .as_ref()
                .and_then(constant_path::qualified_name_or_nil)
                .map(|raw| self.candidates(&raw))
        };
        let Some(owner) = owner else { return };
        let args: Vec<PrismNode<'_>> =
            call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        if singleton_class_named_call(&name, &args) {
            // `record_singleton_class_names` files a `[:singleton, name]`
            // envelope for each literal name the call rewrites; a hook name
            // there is `SingletonHookDecline.records_hook?` evidence. An
            // `attr_writer :x` rewrites only `x=` (#1936).
            let names: Vec<String> = match name.as_str() {
                "alias_method" | "define_method" => args
                    .first()
                    .and_then(super::definitions::literal_symbol_or_string_name)
                    .into_iter()
                    .collect(),
                "remove_method" => args
                    .iter()
                    .filter_map(super::definitions::literal_symbol_or_string_name)
                    .collect(),
                "attr_reader" | "attr_writer" | "attr_accessor" => {
                    let mut names = Vec::new();
                    for base in args
                        .iter()
                        .filter_map(super::definitions::literal_symbol_or_string_name)
                    {
                        if name != "attr_writer" {
                            names.push(base.clone());
                        }
                        if name != "attr_reader" {
                            names.push(format!("{base}="));
                        }
                    }
                    names
                }
                _ => Vec::new(),
            };
            if names.iter().any(|lit| ALL_HOOKS.contains(&lit.as_str())) {
                self.note_hook_owners(&owner);
            }
            if self.is_direct(n) {
                return;
            }
        }
        let up_level = self.frame().singleton && lexical_self;
        // Upstream v0.4.8 `singleton_class_include_recorded?` (#2998): a
        // constant-argument `include` (spelled `include` only — a `send`
        // spelling stays a taint) or `prepend` — `prepend` records through
        // `send(:prepend, P)` too — puts the module on the receiver's
        // singleton.
        let recordable = match self.mixin_view(call) {
            Some(("prepend", view_args, _)) => Some(view_args),
            Some(("include", view_args, false)) if name == "include" => Some(view_args),
            _ => None,
        };
        if !up_level {
            if let Some(view_args) = recordable {
                let consts: Vec<Option<String>> =
                    view_args.iter().map(constant_path::qualified_name_or_nil).collect();
                if !consts.is_empty() && consts.iter().all(Option::is_some) {
                    let names: Vec<String> = consts.into_iter().flatten().collect();
                    if matches!(self.mixin_view(call), Some(("prepend", _, _))) {
                        self.out.singleton_prepends.push((owner.clone(), names.clone()));
                    }
                    self.out.singleton_mixins.push((owner, names));
                    return;
                }
            }
        }
        // `singleton_class_rewrite_tainted?`'s `accumulator.taint(owner,
        // :extend, unnamed: unnamed_singleton_include?(node))` — the
        // unpositioned singleton-side mark the open-surface readers read.
        let unnamed_include = matches!(name.as_str(), "include" | "prepend")
            && args.iter().any(opaque_mixin_argument);
        if unnamed_include {
            self.unnamed(owner.clone(), MixinSide::Extend);
        } else {
            self.wildcard(owner.clone(), MixinSide::Extend);
        }
        self.out.singleton_mixins.push((owner, vec![WILDCARD.to_string()]));
    }

    /// Upstream v0.4.6 (#2094, `record_named_arguments_opaque`): the literal
    /// names a non-neutral receiverless (or `self.`) class-body call passes.
    /// Dynamic surface calls are included: a superset that only declines more.
    fn record_macro_names(&mut self, call: &ruby_prism::CallNode<'_>) {
        if call.receiver().is_some_and(|r| r.as_self_node().is_none()) {
            return;
        }
        let name = constant_string(call.name().as_slice());
        if NAME_NEUTRAL_MACROS.contains(&name.as_str()) {
            return;
        }
        let Some(owner) = self.self_owner() else { return };
        let Some(arguments) = call.arguments() else { return };
        for a in arguments.arguments().iter() {
            let lit = if let Some(d) = a.as_def_node() {
                Some(constant_string(d.name().as_slice()))
            } else {
                super::definitions::literal_symbol_or_string_name(&a)
            };
            if let Some(lit) = lit {
                for o in &owner {
                    let pair = (o.clone(), lit.clone());
                    if !self.out.macro_names.contains(&pair) {
                        self.out.macro_names.push(pair);
                    }
                    if ALL_HOOKS.contains(&lit.as_str()) && self.refine_depth == 0 {
                        self.note_hook_owner(o);
                    }
                }
            }
        }
    }

    fn block_mixes_in(&self, n: &PrismNode<'_>) -> bool {
        struct Finder<'a, 'pr> {
            census: &'a Census<'pr>,
            found: bool,
        }
        impl<'pr> Visit<'pr> for Finder<'_, 'pr> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                if self.census.mixin_view(node).is_some() {
                    self.found = true;
                    return;
                }
                ruby_prism::visit_call_node(self, node);
            }
        }
        let mut f = Finder { census: self, found: false };
        f.visit(n);
        f.found
    }
}

/// `each_class_methods_def` over a `class_methods do … end` block body
/// (#2997): every RECEIVERLESS `def` name, descending until the reference's
/// `CONCERN_BLOCK_STOPS` (a nested `def`, class, module or
/// `class <<` body — a `def self.x` in the block lands on the synthetic
/// module's own singleton, which no chain entry answers with, and so files
/// nowhere here). `None` when the walk meets a shape it does not model.
fn class_methods_def_names(body: &PrismNode<'_>) -> Option<Vec<String>> {
    let mut out = Vec::new();
    fn walk(node: &PrismNode<'_>, out: &mut Vec<String>) {
        if let Some(def) = node.as_def_node() {
            if def.receiver().is_none() {
                out.push(constant_string(def.name().as_slice()));
            }
            return; // CONCERN_BLOCK_STOPS: a def's own body is not entered.
        }
        if node.as_class_node().is_some()
            || node.as_module_node().is_some()
            || node.as_singleton_class_node().is_some()
            || node.as_block_node().is_some()
            || node.as_lambda_node().is_some()
        {
            return; // another scope's defs belong to it (or a nested block).
        }
        for child in compact_children(node) {
            walk(&child, out);
        }
    }
    walk(body, &mut out);
    Some(out)
}

/// The non-public defs a `class_methods do … end` block body writes, using
/// the reference's visibility walk (a bare `private`/`protected` toggle, a
/// `private :x` name, or a `private def x` wrapper). Nested blocks, classes,
/// modules, singleton classes and defs are `CONCERN_BLOCK_STOPS`.
fn class_methods_nonpublic_defs(body: &PrismNode<'_>) -> Option<Vec<String>> {
    let mut vis_map: std::collections::HashMap<String, &'static str> =
        std::collections::HashMap::new();
    fn names_of(arg: &PrismNode<'_>, out: &mut Vec<String>) {
        if let Some(arr) = arg.as_array_node() {
            for el in arr.elements().iter() {
                if let Some(lit) = super::definitions::literal_symbol_or_string_name(&el) {
                    out.push(lit);
                }
            }
        } else if let Some(lit) = super::definitions::literal_symbol_or_string_name(arg) {
            out.push(lit);
        }
    }
    fn walk(
        node: &PrismNode<'_>,
        vis: &mut &'static str,
        map: &mut std::collections::HashMap<String, &'static str>,
    ) {
        if let Some(def) = node.as_def_node() {
            if def.receiver().is_none() {
                map.insert(constant_string(def.name().as_slice()), *vis);
            }
            return;
        }
        if node.as_class_node().is_some()
            || node.as_module_node().is_some()
            || node.as_singleton_class_node().is_some()
            || node.as_block_node().is_some()
            || node.as_lambda_node().is_some()
        {
            return;
        }
        if let Some(call) = node.as_call_node() {
            let name = constant_string(call.name().as_slice());
            if call.receiver().is_none_or(|r| r.as_self_node().is_some())
                && matches!(name.as_str(), "private" | "protected" | "public")
            {
                let args: Vec<PrismNode<'_>> = call
                    .arguments()
                    .map(|a| a.arguments().iter().collect())
                    .unwrap_or_default();
                let target = match name.as_str() {
                    "private" => "private",
                    "protected" => "protected",
                    _ => "public",
                };
                if args.is_empty() {
                    *vis = target;
                    return;
                }
                for a in &args {
                    if let Some(d) = a.as_def_node() {
                        if d.receiver().is_none() {
                            map.insert(constant_string(d.name().as_slice()), target);
                        }
                    } else {
                        let mut names = Vec::new();
                        names_of(a, &mut names);
                        for lit in names {
                            map.insert(lit, target);
                        }
                    }
                }
                return;
            }
        }
        for child in compact_children(node) {
            walk(&child, vis, map);
        }
    }
    let mut vis = "public";
    walk(body, &mut vis, &mut vis_map);
    let mut out: Vec<String> = vis_map
        .into_iter()
        .filter(|(_, v)| *v != "public")
        .map(|(n, _)| n)
        .collect();
    out.sort();
    Some(out)
}

/// `hook_block_singleton_defs` over an `included do … end` /
/// `prepended do … end` block body (#3005): the `def self.x` names the
/// block's statements define on the INCLUDER's singleton, plus a
/// `class << self` body's RECEIVERLESS defs (`each_hook_block_singleton_
/// class`); a `class << self` body with a statement-level visibility call
/// (`private`, `private :x`, …) may make its defs non-public, which the
/// tables cannot hold, so the whole block answers `None` — the caller
/// records nothing and the hook stays as the plain extends/taints read it
/// (the reference files the open hook instead; unported, a disclosed
/// refinement).
fn hook_block_def_names(body: &PrismNode<'_>) -> Option<Vec<String>> {
    let mut out = Vec::new();
    fn walk(node: &PrismNode<'_>, out: &mut Vec<String>) -> bool {
        if let Some(def) = node.as_def_node() {
            if def.receiver().is_some_and(|r| r.as_self_node().is_some()) {
                out.push(constant_string(def.name().as_slice()));
            }
            return true; // CONCERN_BLOCK_STOPS.
        }
        if node.as_block_node().is_some() || node.as_lambda_node().is_some() {
            return true; // CONCERN_BLOCK_STOPS: a nested block's defs define elsewhere.
        }
        if let Some(sc) = node.as_singleton_class_node() {
            if sc.expression().as_self_node().is_some() {
                if let Some(stmts) = sc.body().and_then(|b| b.as_statements_node()) {
                    for s in stmts.body().iter() {
                        if s.as_call_node().is_some_and(|c| {
                            c.receiver().is_none()
                                && matches!(
                                    constant_string(c.name().as_slice()).as_str(),
                                    "private" | "protected" | "public"
                                )
                        }) {
                            return false; // the open shape
                        }
                        if let Some(def) = s.as_def_node() {
                            if def.receiver().is_none() {
                                out.push(constant_string(def.name().as_slice()));
                            }
                        }
                    }
                }
            }
            return true;
        }
        if node.as_class_node().is_some() || node.as_module_node().is_some() {
            return true; // another scope's defs belong to it.
        }
        for child in compact_children(node) {
            if !walk(&child, out) {
                return false;
            }
        }
        true
    }
    if walk(body, &mut out) {
        Some(out)
    } else {
        None
    }
}

/// The first required parameter of a block, when it has one (`b` in
/// `define_singleton_method(:included) { |b| b.extend(X) }`).
fn hook_block_parameter(block: &ruby_prism::BlockNode<'_>) -> Option<String> {
    let params = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())?;
    let first = params.requireds().iter().next()?.as_required_parameter_node()?;
    Some(constant_string(first.name().as_slice()))
}

/// Scans a hook block's body for mixin calls on the includer — a
/// receiverless `extend` in an `included do` block, or `param.extend` in a
/// `define_singleton_method(:included)` block — returning the named
/// constant targets and whether any call opens the hook (non-constant /
/// nested / sent / singleton_class / eval reshape). The reference's
/// `scan_hook_body` + `hook_singleton_reshape?`; a concern block passes only
/// `send_extend?` (`record_concern_hook_block`), not the reshape arm.
fn scan_hook_block_extends(
    body: &PrismNode<'_>,
    param: Option<&str>,
    allow_reshape: bool,
) -> (Vec<String>, bool) {
    let target = |recv: Option<&PrismNode<'_>>| match param {
        Some(name) => recv
            .and_then(|r| r.as_local_variable_read_node())
            .is_some_and(|lv| constant_string(lv.name().as_slice()) == name),
        None => recv.is_none_or(|r| r.as_self_node().is_some()),
    };
    let direct: std::collections::HashSet<(usize, usize)> = body
        .as_statements_node()
        .map(|s| s.body().iter().map(|n| span_key(&n)).collect())
        .unwrap_or_else(|| std::iter::once(span_key(body)).collect());
    let mut named = Vec::new();
    let mut open = false;
    fn walk(
        node: &PrismNode<'_>,
        target: &dyn Fn(Option<&PrismNode<'_>>) -> bool,
        direct: &std::collections::HashSet<(usize, usize)>,
        allow_reshape: bool,
        named: &mut Vec<String>,
        open: &mut bool,
    ) {
        if let Some(call) = node.as_call_node() {
            let name = constant_string(call.name().as_slice());
            let recv = call.receiver();
            let args: Vec<PrismNode<'_>> =
                call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            if name == "extend" && target(recv.as_ref()) {
                let consts: Vec<Option<String>> = args
                    .iter()
                    .map(constant_path::qualified_name_or_nil)
                    .collect();
                if !args.is_empty() && consts.iter().all(Option::is_some) {
                    named.extend(consts.into_iter().flatten());
                    if !direct.contains(&span_key(node)) {
                        *open = true;
                    }
                } else {
                    *open = true;
                }
            } else {
                let sent_extend = matches!(name.as_str(), "send" | "public_send" | "__send__")
                    && args
                        .first()
                        .and_then(super::definitions::literal_symbol_or_string_name)
                        .as_deref()
                        == Some("extend")
                    && target(recv.as_ref());
                let singleton_mixin = allow_reshape
                    && matches!(name.as_str(), "include" | "prepend")
                    && recv.as_ref().and_then(|r| r.as_call_node()).is_some_and(|sc| {
                        constant_string(sc.name().as_slice()) == "singleton_class"
                            && sc.arguments().is_none()
                            && target(sc.receiver().as_ref())
                    });
                let eval = allow_reshape
                    && matches!(
                        name.as_str(),
                        "class_eval"
                            | "class_exec"
                            | "module_eval"
                            | "module_exec"
                            | "instance_eval"
                            | "instance_exec"
                    )
                    && target(recv.as_ref());
                if sent_extend || singleton_mixin || eval {
                    *open = true;
                }
            }
        }
        for child in compact_children(node) {
            walk(&child, target, direct, allow_reshape, named, open);
        }
    }
    walk(body, &target, &direct, allow_reshape, &mut named, &mut open);
    (named, open)
}

/// `runs_body_block_once?` (scope_indexer.rb, the extends walk's block
/// reach): a DIRECT body-statement call whose block provably runs once with
/// the body's `self` — `tap`/`then` on a literal receiver, an iterator over
/// a non-empty literal Array (no splats: `each`/`each_with_index`/`map`) or
/// Hash (all-assoc: `each`/`each_pair`/`each_key`/`each_value`/`map`), a
/// positive `Integer#times`, `upto`/`downto` in the running order, and an
/// Integer-literal non-empty Range's `each`/`map`/`step(n)`. A constant or
/// variable receiver may never yield, so it is not one.
fn runs_body_block_once(name: &str, recv: Option<&PrismNode<'_>>, args: &[PrismNode<'_>]) -> bool {
    if matches!(name, "tap" | "then") {
        return recv.is_some_and(|r| {
            r.as_integer_node().is_some()
                || r.as_float_node().is_some()
                || r.as_string_node().is_some()
                || r.as_symbol_node().is_some()
                || r.as_array_node().is_some()
                || r.as_hash_node().is_some()
                || r.as_range_node().is_some()
                || r.as_nil_node().is_some()
                || r.as_true_node().is_some()
                || r.as_false_node().is_some()
        });
    }
    let Some(r) = recv else { return false };
    if let Some(arr) = r.as_array_node() {
        return ARRAY_ITERATORS.contains(&name)
            && !arr.elements().is_empty()
            && arr.elements().iter().all(|e| e.as_splat_node().is_none());
    }
    if let Some(h) = r.as_hash_node() {
        return HASH_ITERATORS.contains(&name)
            && !h.elements().is_empty()
            && h.elements().iter().all(|e| e.as_assoc_node().is_some());
    }
    if let Some(i) = r.as_integer_node() {
        let value = prism_int_value(&i.value());
        let limit = args
            .first()
            .and_then(|a| a.as_integer_node())
            .and_then(|l| prism_int_value(&l.value()));
        return match name {
            "times" => args.is_empty() && value.is_some_and(|v| v > 0),
            "upto" => args.len() == 1 && value.zip(limit).is_some_and(|(v, l)| v <= l),
            "downto" => args.len() == 1 && value.zip(limit).is_some_and(|(v, l)| v >= l),
            _ => false,
        };
    }
    if let Some(p) = r.as_parentheses_node() {
        // `(1..3).each` / `(1..3).map` / `(1..3).step(2)`: an Integer-literal
        // Range that is not empty.
        let body = p.body();
        let range = body.and_then(|b| b.as_statements_node()).and_then(|s| {
            let mut it = s.body().iter();
            let first = it.next();
            (it.next().is_none()).then_some(first).flatten()
        });
        let Some(range) = range else { return false };
        let Some(range) = range.as_range_node() else { return false };
        let (low, high) = (
            range
                .left()
                .and_then(|l| l.as_integer_node())
                .and_then(|n| prism_int_value(&n.value())),
            range
                .right()
                .and_then(|r| r.as_integer_node())
                .and_then(|n| prism_int_value(&n.value())),
        );
        if let (Some(low), Some(high)) = (low, high) {
            let non_empty = if range.is_exclude_end() { low < high } else { low <= high };
            if non_empty {
                return match name {
                    "each" | "map" => args.is_empty(),
                    "step" => {
                        args.len() == 1
                            && args
                                .first()
                                .and_then(|a| a.as_integer_node())
                                .and_then(|n| prism_int_value(&n.value()))
                                .is_some_and(|v| v > 0)
                    }
                    _ => false,
                };
            }
        }
    }
    false
}

/// A small integer literal's value (`3.times`'s `3`), or `None` for a
/// multi-digit literal the once-block bounds do not need to model.
fn prism_int_value(i: &ruby_prism::Integer<'_>) -> Option<i64> {
    let (negative, digits) = i.to_u32_digits();
    if digits.len() == 1 {
        let v = i64::from(digits[0]);
        Some(if negative { -v } else { v })
    } else {
        None
    }
}

/// The side a Forwardable macro defines on before the lexical `extend`
/// settles it (`Source::ForwardableDelegators::AMBIGUOUS`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForwardableMacroSide {
    Instance,
    Singleton,
    Ambiguous,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForwardableShape {
    Alias,
    List,
    Hash,
}

/// `Source::ForwardableDelegators::Delegation`: the literal method names a
/// delegator macro defines, whether its syntax also hides names, and the side
/// its own spelling selects.
struct ForwardableDelegation {
    side: ForwardableMacroSide,
    names: Vec<String>,
    open: bool,
}

/// `Source::ForwardableDelegators.of` — an implicit-self or `self.`
/// delegator macro call, or `None` for another receiver/shape. Ruby 4.0's
/// `forwardable.rb` is the oracle: `def_instance_*` / `instance_delegate`
/// are instance-side, `def_single_*` / `single_delegate` singleton-side, and
/// `def_delegator(s)` / `delegate` ambiguous. A splat that hides which
/// argument is the accessor opens the surface without reading the shape.
fn forwardable_delegation(call: &ruby_prism::CallNode<'_>) -> Option<ForwardableDelegation> {
    if call.receiver().is_some_and(|r| r.as_self_node().is_none()) {
        return None;
    }
    let name = constant_string(call.name().as_slice());
    let (side, shape) = match name.as_str() {
        "def_instance_delegator" => (ForwardableMacroSide::Instance, ForwardableShape::Alias),
        "def_instance_delegators" => (ForwardableMacroSide::Instance, ForwardableShape::List),
        "instance_delegate" => (ForwardableMacroSide::Instance, ForwardableShape::Hash),
        "def_single_delegator" => (ForwardableMacroSide::Singleton, ForwardableShape::Alias),
        "def_single_delegators" => (ForwardableMacroSide::Singleton, ForwardableShape::List),
        "single_delegate" => (ForwardableMacroSide::Singleton, ForwardableShape::Hash),
        "def_delegator" => (ForwardableMacroSide::Ambiguous, ForwardableShape::Alias),
        "def_delegators" => (ForwardableMacroSide::Ambiguous, ForwardableShape::List),
        "delegate" => (ForwardableMacroSide::Ambiguous, ForwardableShape::Hash),
        _ => return None,
    };
    let args: Vec<PrismNode<'_>> =
        call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let splats: Vec<usize> = args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| a.as_splat_node().is_some().then_some(i))
        .collect();
    if !splats.is_empty() && (shape != ForwardableShape::List || splats.contains(&0)) {
        return Some(ForwardableDelegation { side, names: Vec::new(), open: true });
    }
    let push_name = |node: &PrismNode<'_>, names: &mut Vec<String>, open: &mut bool| {
        if let Some(n) = super::definitions::literal_symbol_or_string_name(node) {
            names.push(n);
        } else {
            *open = true;
        }
    };
    let (names, open) = match shape {
        ForwardableShape::Alias => {
            if !(2..=3).contains(&args.len()) {
                return None;
            }
            let mut names = Vec::new();
            let mut open = false;
            push_name(args.last().expect("alias arity"), &mut names, &mut open);
            (names, open)
        }
        ForwardableShape::List => {
            if args.is_empty() {
                return None;
            }
            let mut names = Vec::new();
            let mut open = false;
            for a in args.iter().skip(1) {
                push_name(a, &mut names, &mut open);
            }
            (names, open)
        }
        ForwardableShape::Hash => {
            if args.len() != 1 {
                return None;
            }
            let first = args.first().expect("hash arity");
            let elements: Vec<PrismNode<'_>> = if let Some(hash) = first.as_keyword_hash_node() {
                hash.elements().iter().collect()
            } else if let Some(hash) = first.as_hash_node() {
                hash.elements().iter().collect()
            } else {
                return None;
            };
            let mut names = Vec::new();
            let mut open = false;
            for element in elements {
                let Some(assoc) = element.as_assoc_node() else {
                    return Some(ForwardableDelegation { side, names: Vec::new(), open: true });
                };
                let key = assoc.key();
                let key_nodes: Vec<PrismNode<'_>> = if let Some(array) = key.as_array_node() {
                    array.elements().iter().collect()
                } else {
                    vec![key]
                };
                let mut key_open = false;
                let mut key_names = Vec::new();
                for key in &key_nodes {
                    push_name(key, &mut key_names, &mut key_open);
                }
                if key_open {
                    open = true;
                } else {
                    names.extend(key_names);
                }
            }
            (names, open)
        }
    };
    Some(ForwardableDelegation { side, names, open })
}

/// `singleton_receiver_constant_name`: the constant a `class << X` operand
/// names, or `None` when the operand is not constant-shaped. Both read
/// spellings (`Foo`, `A::Foo`, `::Foo`, `self::Foo`, `expr::Foo`) render
/// LENIENTLY (a dynamic or `self` base contributes nothing) and both
/// constant-write spellings (`Foo = expr`, `A::Foo = expr`) resolve to the
/// same unqualified rendering.
fn singleton_receiver_constant_name(node: &PrismNode<'_>) -> Option<String> {
    if node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some() {
        return constant_path::qualified_name(node);
    }
    if let Some(write) = node.as_constant_write_node() {
        return Some(constant_string(write.name().as_slice()));
    }
    if let Some(write) = node.as_constant_path_write_node() {
        return constant_path::qualified_name(&write.target().as_node());
    }
    None
}

/// The bare or rooted `Forwardable` / `SingleForwardable` constant of an
/// `extend` argument (`Foo::Forwardable` does not count, matching the
/// reference's `forwardable_module_name`).
fn forwardable_extend_side(node: &PrismNode<'_>) -> Option<ForwardableMacroSide> {
    if node.as_constant_read_node().is_none() && !constant_path::rooted(node) {
        return None;
    }
    match constant_path::qualified_name_or_nil(node)?.as_str() {
        "Forwardable" => Some(ForwardableMacroSide::Instance),
        "SingleForwardable" => Some(ForwardableMacroSide::Singleton),
        _ => None,
    }
}

/// Whether a definer's argument list starts with a name that is not a Symbol
/// or String literal (the reference's `computed_first_name?`).
fn computed_first_name(args: &[PrismNode<'_>]) -> bool {
    args.first().is_some_and(|a| super::definitions::literal_symbol_or_string_name(a).is_none())
}

/// The `attr_*` macro a receiverless or `self.` call spells, directly or as
/// `send(:attr_accessor, …)` (`attr_macro` in the reference).
fn attr_macro_kind(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    if call.receiver().is_some_and(|r| r.as_self_node().is_none()) {
        return None;
    }
    let name = constant_string(call.name().as_slice());
    if matches!(name.as_str(), "attr_reader" | "attr_writer" | "attr_accessor") {
        return Some(name);
    }
    if !matches!(name.as_str(), "send" | "__send__" | "public_send") {
        return None;
    }
    let first = call.arguments()?.arguments().iter().next()?;
    let macro_name = super::definitions::literal_symbol_or_string_name(&first)?;
    matches!(macro_name.as_str(), "attr_reader" | "attr_writer" | "attr_accessor")
        .then_some(macro_name)
}

impl<'pr> Census<'pr> {
    /// Instance owners a bare / `self` contribution files on. A singleton
    /// frame's `define_method` is singleton-side and contests nothing here.
    /// `instance_eval` clears `owner`; the named receiver is `eval_owner`,
    /// not that cleared field.
    fn named_instance_owner(&self) -> Option<Vec<String>> {
        let frame = self.frame();
        if frame.singleton {
            return None;
        }
        if let Some(owner) = &frame.owner {
            if owner.iter().any(|o| !o.is_empty()) {
                return Some(owner.clone());
            }
        }
        frame
            .eval_owner
            .clone()
            .filter(|o| o.iter().any(|n| !n.is_empty()))
    }

    /// The class a constant receiver names, or the named instance owner for
    /// a bare / `self` / other receiver. A constant is filed on that class,
    /// not on the enclosing one, and stays instance-side inside `class <<`.
    fn call_instance_owners(&self, recv: Option<&PrismNode<'_>>) -> Option<Vec<String>> {
        if let Some(recv) = recv {
            if recv.as_self_node().is_none() {
                if let Some(raw) = constant_path::qualified_name_or_nil(recv) {
                    return Some(if constant_path::rooted(recv) {
                        vec![raw]
                    } else {
                        self.candidates(&raw)
                    });
                }
            }
        }
        self.named_instance_owner()
    }

    fn contest_instance(&mut self, owners: &[String], name: &str) {
        if name.is_empty() {
            return;
        }
        for owner in owners {
            if !owner.is_empty() {
                self.out
                    .contested_envelopes
                    .push((owner.clone(), name.to_string()));
            }
        }
    }

    fn note_def_instance_envelope(&mut self, node: &ruby_prism::DefNode<'pr>) {
        // `def` / `def self.` inside `instance_eval` bind on the singleton.
        // A receiverless `def` in a class_eval block is instance-side.
        if node.receiver().is_some() || self.frame().owner.is_none() || self.frame().singleton {
            return;
        }
        if !self
            .possible_contributions
            .contains(&span_key(&node.as_node()))
        {
            return;
        }
        let Some(owners) = self.frame().owner.clone() else {
            return;
        };
        let name = constant_string(node.name().as_slice());
        self.contest_instance(&owners, &name);
    }

    fn note_alias_instance_envelope(&mut self, node: &ruby_prism::AliasMethodNode<'pr>) {
        if !self
            .possible_contributions
            .contains(&span_key(&node.as_node()))
        {
            return;
        }
        if let (Some(name), Some(owners)) = (literal_name(&node.new_name()), self.named_instance_owner())
        {
            self.contest_instance(&owners, &name);
        }
        // `record_method_envelope_opaque` contests the old name on both sides.
        let Some(old) = literal_name(&node.old_name()) else {
            return;
        };
        let owners = self
            .frame()
            .owner
            .clone()
            .or_else(|| self.frame().eval_owner.clone());
        if let Some(owners) = owners {
            self.contest_instance(&owners, &old);
        }
    }

    fn note_call_instance_envelope(
        &mut self,
        node: &ruby_prism::CallNode<'pr>,
        name: &str,
        args: &[PrismNode<'pr>],
        recv: Option<&PrismNode<'pr>>,
    ) {
        if !self
            .possible_contributions
            .contains(&span_key(&node.as_node()))
        {
            return;
        }
        let Some(owners) = self.call_instance_owners(recv) else {
            return;
        };
        if name == "define_method" {
            if let Some(method) = args.first().and_then(literal_name) {
                self.contest_instance(&owners, &method);
            }
            return;
        }
        if matches!(name, "send" | "public_send" | "__send__")
            && args.first().and_then(literal_name).as_deref() == Some("define_method")
        {
            if let Some(method) = args.get(1).and_then(literal_name) {
                self.contest_instance(&owners, &method);
            }
            return;
        }
        if let Some((reader, writer, names)) = attr_envelope_names(name, args) {
            for method in names {
                if reader {
                    self.contest_instance(&owners, &method);
                }
                if writer {
                    self.contest_instance(&owners, &format!("{method}="));
                }
            }
            return;
        }
        if name == "alias_method" {
            let foreign = recv.is_some_and(|r| {
                r.as_self_node().is_none() && constant_path::qualified_name_or_nil(r).is_none()
            });
            if foreign {
                return;
            }
            if let Some(method) = args.first().and_then(literal_name) {
                if args.get(1).and_then(literal_name).is_some() {
                    self.contest_instance(&owners, &method);
                }
            }
        }
    }
}

/// Literal `attr_*` names a possible call records, directly or as
/// `send(:attr_reader, :foo)`. `(reader, writer, bases)`.
fn attr_envelope_names(name: &str, args: &[PrismNode<'_>]) -> Option<(bool, bool, Vec<String>)> {
    let (reader, writer, rest): (bool, bool, &[PrismNode<'_>]) =
        if matches!(name, "attr_reader" | "attr_writer" | "attr_accessor") {
            (name != "attr_writer", name != "attr_reader", args)
        } else if matches!(name, "send" | "public_send" | "__send__") {
            let macro_name = args.first().and_then(literal_name)?;
            if !matches!(macro_name.as_str(), "attr_reader" | "attr_writer" | "attr_accessor") {
                return None;
            }
            (
                macro_name != "attr_writer",
                macro_name != "attr_reader",
                args.get(1..).unwrap_or(&[]),
            )
        } else {
            return None;
        };
    let names: Vec<String> = rest.iter().filter_map(literal_name).collect();
    if names.is_empty() {
        return None;
    }
    Some((reader, writer, names))
}

impl<'pr> Visit<'pr> for Census<'pr> {    fn visit_program_node(&mut self, node: &ruby_prism::ProgramNode<'pr>) {
        let statements = node.statements();
        let statements_node = statements.as_node();
        for s in statements.body().iter() {
            let key = span_key(&s);
            self.direct.insert(key);
            if s.as_call_node().is_some() {
                self.statement_bodies.insert(key, node_copy(&statements_node));
            }
        }
        self.main_self = collect_main_self_calls(&statements_node);
        ruby_prism::visit_program_node(self, node);
    }

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        if let Some(sup) = node.superclass() {
            self.visit(&sup);
        }
        let path = node.constant_path();
        let name = constant_path::qualified_name(&path).unwrap_or_default();
        let rooted = constant_path::rooted(&path);
        let self_anchored = constant_path::self_anchored(&path);
        self.declaration(&node.as_node(), name, node.body(), rooted, self_anchored, false);
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let path = node.constant_path();
        let name = constant_path::qualified_name(&path).unwrap_or_default();
        let rooted = constant_path::rooted(&path);
        let self_anchored = constant_path::self_anchored(&path);
        self.declaration(&node.as_node(), name, node.body(), rooted, self_anchored, true);
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let expr = node.expression();
        self.visit(&expr);
        let is_self = expr.as_self_node().is_some();
        // Upstream v0.4.8 (#3010): `class << Const` is followed as the
        // constant's own singleton; `class << obj` names something this
        // walk cannot resolve to a class.
        // `singleton_body_prefix`: `class << self` inside an already
        // singleton body opens the singleton's own singleton, which nothing
        // names; elsewhere it follows the enclosing self (including an
        // `instance_eval` receiver's singleton).
        let nested_self = is_self && self.frame().singleton;
        let owner = if nested_self {
            None
        } else if is_self {
            self.self_owner()
        } else {
            singleton_receiver_constant_name(&expr).map(|raw| self.candidates(&raw))
        };
        // `class << self` inside `X.instance_eval { … }` opens `X`'s singleton.
        let eval_owner = if is_self && !nested_self {
            self.self_owner()
        } else {
            None
        };
        // `MixinAccumulator#class_body` — registered only where the
        // reference's walks register one: declaration bodies (in
        // [`declaration`]) and a FIRST-LEVEL `class << self`'s — `opens_self =
        // self && !in_singleton`. `class << Const`
        // (`walk_extends_constant_singleton`) and a nested `class << self`
        // inside a singleton body register nothing: a computed `send` in
        // either stays a taint.
        let registrable = is_self && !self.frame().singleton;
        if registrable {
            if let Some(b) = node.body() {
                self.class_bodies.push(node_copy(&b));
            }
            // A direct `class << self` body's statements are positioned as
            // the class body's are (the reference's `accumulator.direct_body`
            // in `walk_extends_singleton_class`): a direct `prepend Q` /
            // `include M` there is not an unpositioned edge.
            if let Some(stmts) = node.body().and_then(|b| b.as_statements_node()) {
                for s in stmts.body().iter() {
                    self.direct.insert(span_key(&s));
                }
            }
        }
        let method_class = is_self && self.frame().class_self;
        self.frames.push(Frame {
            owner,
            singleton: true,
            uncertain: false,
            class_self: true,
            method_class,
            eval_owner,
            self_base: None,
            opaque: false,
        });
        // `collect_declared_constant_names` — a `class <<` body's cref is the
        // unnameable singleton: bare and `self::` declarations inside name
        // nothing while explicit-base paths still re-anchor lexically. The
        // mixin walk's `singleton_cref` and the scan's `unnameable_cref`
        // both set it.
        self.unnameable += 1;
        self.scan_unnameable += 1;
        if let Some(b) = node.body() {
            self.visit(&b);
        }
        self.unnameable -= 1;
        self.scan_unnameable -= 1;
        self.frames.pop();
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        self.note_def_instance_envelope(node);
        let name = constant_string(node.name().as_slice());
        let recv_self = node.receiver().is_some_and(|r| r.as_self_node().is_some());
        let singleton_def = recv_self || (node.receiver().is_none() && self.frame().singleton);
        // `hook_def_params` — the parameters of ANY `def` named in `HOOK_DEFS`
        // (an instance `def included(base)` binds `base` the same as
        // `def self.included(base)`; the extends walk needs it for the
        // `included` / `inherited` hooks `extend` runs), at any `def` depth.
        let hook = HOOK_DEFS.contains(&name.as_str());
        if self.in_def == 0 {
            if let Some(receiver) = node.receiver() {
                if receiver.as_self_node().is_none() {
                    if let Some(raw) = constant_path::qualified_name_or_nil(&receiver) {
                        let lexical_self = self.owner().is_some_and(|owner| {
                            let written = raw.trim_start_matches("::");
                            owner.iter().any(|o| {
                                o == written || o.ends_with(&format!("::{written}"))
                            })
                        });
                        if !lexical_self {
                            let candidates = if constant_path::rooted(&receiver) {
                                vec![raw]
                            } else {
                                self.candidates(&raw)
                            };
                            for c in candidates {
                                self.out
                                    .object_singleton_definers
                                    .push((c, name.clone()));
                            }
                        }
                    }
                }
            }
            if let Some(owner) = self.owner() {
                // `def_side`'s singleton arms; a foreign `def X.nil?` records nothing.
                let lexical_self_const = node
                    .receiver()
                    .and_then(|r| constant_path::qualified_name_or_nil(&r))
                    .is_some_and(|written| {
                        let written = written.trim_start_matches("::");
                        owner.iter().any(|o| {
                            o == written || o.ends_with(&format!("::{written}"))
                        })
                    });
                if name == "nil?" && (singleton_def || lexical_self_const) {
                    self.out.nil_singleton_defs.extend(owner.iter().cloned());
                }
                for o in &owner {
                    if !self.out.def_owners.contains(o) {
                        self.out.def_owners.push(o.clone());
                    }
                }
                if !singleton_def && node.receiver().is_none() {
                    for o in &owner {
                        if !self.out.instance_def_owners.contains(o) {
                            self.out.instance_def_owners.push(o.clone());
                        }
                    }
                }
                if singleton_def {
                    // `def_side` answers nil for `def self.x` inside a
                    // `class << self` body (it defines on the singleton's own
                    // singleton), so it records no hook on the enclosing owner.
                    let real_singleton_def =
                        !(recv_self_in_singleton(node, self.frame().singleton));
                    if self.refine_depth == 0 && real_singleton_def {
                        if ALL_HOOKS.contains(&name.as_str()) {
                            self.out.dirty_owners.extend(owner.iter().cloned());
                        }
                        // `extend_reshapes_instance?` — `extended` / `extend_object`
                        // on the extended module's singleton is a hook `extend`
                        // runs.
                        if ["extended", "extend_object"].contains(&name.as_str()) {
                            self.out.extend_hook_owners.extend(owner.iter().cloned());
                        }
                    }
                    let key = span_key(&node.as_node());
                    let recorded = self.direct.contains(&key) || self.recorded_arg_defs.contains(&key);
                    if !recorded && !self.frame().singleton {
                        for o in &owner {
                            self.out.possible_singletons.push((o.clone(), name.clone()));
                        }
                    }
                } else if node.receiver().is_none() {
                    let key = span_key(&node.as_node());
                    let recorded = self.direct.contains(&key) || self.recorded_arg_defs.contains(&key);
                    for o in &owner {
                        if !recorded {
                            self.out.possible_methods.push((o.clone(), name.clone()));
                        }
                        if self.frame().uncertain {
                            self.out.contested_visibilities.push((o.clone(), name.clone()));
                        }
                    }
                    if name == "method_missing" {
                        self.out.dirty_owners.extend(owner.iter().cloned());
                        if self.refine_depth == 0 {
                            for o in &owner {
                                if !self.out.instance_method_missing_owners.contains(o) {
                                    self.out.instance_method_missing_owners.push(o.clone());
                                }
                            }
                        }
                    }
                    // `SingletonHookDecline.records_hook?` counts a hook
                    // `def` on EITHER side: a module's instance
                    // `def inherited` is a hook once extended.
                    if ALL_HOOKS.contains(&name.as_str()) {
                        self.note_hook_owners(&owner);
                        if self.refine_depth == 0 {
                            for o in &owner {
                                if !self.out.instance_hook_def_owners.contains(o) {
                                    self.out.instance_hook_def_owners.push(o.clone());
                                }
                            }
                        }
                    }
                    // `INSTANCE_EXTEND_HOOKS` — the instance-side hooks an
                    // `extend` runs on the extended module.
                    if ["included", "append_features", "prepended", "prepend_features", "inherited"]
                        .contains(&name.as_str())
                    {
                        self.out.extend_hook_owners.extend(owner.iter().cloned());
                    }
                }
                // A constant receiver's `def X.hook` files under X's
                // candidates, as `discovered_singleton_def_nodes[X]` does.
                if let Some(r) = node.receiver() {
                    if r.as_self_node().is_none() {
                        if let Some(raw) = constant_path::qualified_name(&r) {
                            if ["extended", "extend_object"].contains(&name.as_str()) {
                                let owners = if constant_path::rooted(&r) {
                                    vec![raw]
                                } else {
                                    self.candidates(&raw)
                                };
                                self.out.extend_hook_owners.extend(owners);
                            }
                        }
                    }
                }
            } else if node.receiver().is_none() || recv_self {
                // `instance_eval` / `instance_exec` on a named receiver: a
                // receiverless `def` and a `def self.x` both bind on the
                // receiver's singleton side (`def_context` in the
                // reference files `def self.x` there too).
                if let Some(owner) = self.instance_eval_singleton_owner() {
                    for o in &owner {
                        if !self.out.def_owners.contains(o) {
                            self.out.def_owners.push(o.clone());
                        }
                    }
                    if self.refine_depth == 0 {
                        if ALL_HOOKS.contains(&name.as_str()) {
                            self.out.dirty_owners.extend(owner.iter().cloned());
                        }
                        if ["extended", "extend_object"].contains(&name.as_str()) {
                            self.out.extend_hook_owners.extend(owner.iter().cloned());
                        }
                    }
                }
            }
            // A `def Const.hook` (`record_foreign_singleton_def`'s envelope
            // and `record_def_method`'s singleton entry) is hook evidence on
            // every candidate the constant can denote, inside the class or
            // at the top level. `constant_receiver_candidates` renders the
            // path leniently, so a `self::`-anchored receiver qualifies under
            // the lexical nesting.
            if ALL_HOOKS.contains(&name.as_str()) {
                if let Some(r) = node.receiver() {
                    if r.as_self_node().is_none() {
                        if let Some(raw) = constant_path::qualified_name(&r) {
                            let owners = if constant_path::rooted(&r) {
                                vec![raw]
                            } else {
                                self.candidates(&raw)
                            };
                            self.note_hook_owners(&owners);
                        }
                    }
                }
            }
        }
        let saved_hooks = self.hook_params.len();
        let saved_hook_frames = self.hook_frames.len();
        if hook {
            if let Some(params) = node.parameters() {
                for p in params.requireds().iter().chain(params.optionals().iter()) {
                    if let Some(rp) = p.as_required_parameter_node() {
                        self.hook_params.push(constant_string(rp.name().as_slice()));
                    } else if let Some(op) = p.as_optional_parameter_node() {
                        self.hook_params.push(constant_string(op.name().as_slice()));
                    }
                }
            }
        }
        // `record_hook_extends` (#2975): only an `included`/`prepended`
        // hook the module's own body declares (a SINGLETON-side def at
        // body level, `def self.included(b)` or one under `class << self`)
        // runs for an includer, so only its body is scanned for the
        // `base.extend(X)` edges. The hook's DIRECT statements are the
        // placeable ones (`placeable_hook_statements`).
        if self.in_def == 0
            && matches!(name.as_str(), "included" | "prepended")
            && singleton_def
        {
            if let Some(owner) = self.owner() {
                let mut direct = std::collections::HashSet::new();
                if let Some(b) = node.body() {
                    if let Some(stmts) = b.as_statements_node() {
                        for s in stmts.body().iter() {
                            direct.insert(span_key(&s));
                        }
                    }
                }
                let hook_kind = if name == "included" {
                    HookExtendKind::Included
                } else {
                    HookExtendKind::Prepended
                };
                let mut exits = Vec::new();
                if let Some(body) = node.body() {
                    if let Some(stmts) = body.as_statements_node() {
                        for statement in stmts.body().iter() {
                            if hook_statement_exits_early(&statement, false) {
                                exits.push(span_key(&statement).0);
                            }
                        }
                    } else if hook_statement_exits_early(&body, false) {
                        exits.push(span_key(&body).0);
                    }
                }
                self.hook_frames.push(HookCtx {
                    owner: owner.join("::"),
                    hook: hook_kind,
                    direct,
                    exits,
                });
            }
        }
        self.in_def += 1;
        ruby_prism::visit_def_node(self, node);
        self.in_def -= 1;
        self.hook_params.truncate(saved_hooks);
        self.hook_frames.truncate(saved_hook_frames);
    }

    fn visit_alias_method_node(&mut self, node: &ruby_prism::AliasMethodNode<'pr>) {
        self.note_alias_instance_envelope(node);
        let new_name = super::definitions::literal_symbol_or_string_name(&node.new_name());
        if self.in_def == 0 && self.frame().singleton && new_name.as_deref() == Some("nil?") {
            if let Some(owner) = self.owner() {
                self.out.nil_singleton_definers.extend(owner);
            }
        }
        if self.in_def == 0 && self.refine_depth == 0 {
            // `record_alias_method` files the new name on the body's side
            // and `record_method_envelope_opaque` the old name on both sides:
            // either literal hook name is hook evidence.
            let old_name = super::definitions::literal_symbol_or_string_name(&node.old_name());
            let hook = [new_name.as_deref(), old_name.as_deref()]
                .into_iter()
                .flatten()
                .any(|n| ALL_HOOKS.contains(&n));
            if hook {
                if let Some(owner) = self.self_owner().filter(|o| !o.is_empty()) {
                    self.note_hook_owners(&owner);
                }
            }
        }
        ruby_prism::visit_alias_method_node(self, node);
    }

    fn visit_undef_node(&mut self, node: &ruby_prism::UndefNode<'pr>) {
        if self.in_def == 0 && self.refine_depth == 0 {
            // `record_undef` files every literal name's opaque envelope on
            // both sides: a hook name there is hook evidence.
            let hook = node
                .names()
                .iter()
                .any(|n| {
                    super::definitions::literal_symbol_or_string_name(&n)
                        .is_some_and(|lit| ALL_HOOKS.contains(&lit.as_str()))
                });
            if hook {
                if let Some(owner) = self.self_owner().filter(|o| !o.is_empty()) {
                    self.note_hook_owners(&owner);
                }
            }
        }
        ruby_prism::visit_undef_node(self, node);
    }

    fn visit_multi_write_node(&mut self, node: &ruby_prism::MultiWriteNode<'pr>) {
        // A multiple assignment writes each CONSTANT target in the
        // enclosing namespace (`Integer, X = v`): non-memo, def-nested
        // writes out of scope, exactly as the singleton-write arm reads
        // them.
        if self.in_def == 0 {
            for t in node.lefts().iter().chain(node.rights().iter()) {
                if let Some(ct) = t.as_constant_target_node() {
                    let bare = constant_string(ct.name().as_slice());
                    if !bare.is_empty() {
                        self.out.shadow_writes.push((self.prefix.clone(), bare));
                    }
                }
            }
        }
        ruby_prism::visit_multi_write_node(self, node);
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let n = node.as_node();
        let name = constant_string(node.name().as_slice());
        let args: Vec<PrismNode<'pr>> =
            node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let recv = node.receiver();
        let direct = self.is_direct(&n);
        self.note_call_instance_envelope(node, &name, &args, recv.as_ref());
        // `record_define_method` / `record_constant_define_method` /
        // `record_constant_singleton_definer`: a literal hook name a
        // `define_method` / `define_singleton_method` defines on a constant
        // receiver (or the lexical self) is hook evidence for that owner.
        if self.in_def == 0 && self.refine_depth == 0 {
            let literal_hook = |idx: usize| {
                args.get(idx)
                    .and_then(super::definitions::literal_symbol_or_string_name)
                    .filter(|lit| ALL_HOOKS.contains(&lit.as_str()))
            };
            if name == "define_method" && literal_hook(0).is_some() {
                if let Some(r) = recv.as_ref() {
                    if r.as_self_node().is_none() {
                        // `record_constant_define_method` resolves through
                        // `singleton_class_owner`, which is strict about a
                        // dynamic / `self::` base.
                        if let Some(raw) = constant_path::qualified_name_or_nil(r) {
                            let owners = if constant_path::rooted(r) {
                                vec![raw]
                            } else {
                                self.candidates(&raw)
                            };
                            self.note_hook_owners(&owners);
                        } else if let Some(owner) = self.self_owner() {
                            self.note_hook_owners(&owner);
                        }
                    } else if let Some(owner) = self.self_owner() {
                        self.note_hook_owners(&owner);
                    }
                } else if let Some(owner) = self.self_owner() {
                    self.note_hook_owners(&owner);
                }
            } else if name == "define_singleton_method" && literal_hook(0).is_some() {
                if let Some(r) = recv.as_ref() {
                    if r.as_self_node().is_none() {
                        // `record_constant_singleton_definer` resolves the
                        // receiver through `constant_receiver_candidates`,
                        // whose render is lenient (`self::Q` qualifies under
                        // the lexical nesting).
                        if let Some(raw) = constant_path::qualified_name(r) {
                            let owners = if constant_path::rooted(r) {
                                vec![raw]
                            } else {
                                self.candidates(&raw)
                            };
                            self.note_hook_owners(&owners);
                        }
                    } else if let Some(owner) = self.self_owner() {
                        self.note_hook_owners(&owner);
                    }
                } else if let Some(owner) = self.self_owner() {
                    self.note_hook_owners(&owner);
                }
            }
        }
        let mut direct_modifier = false;
        // Reference v0.4.4 `visibility_call_parts` (#1633): receiverless, on
        // `self`, or `send(:private, …)`; a block is ignored.
        let parts = if self.in_def == 0 {
            super::definitions::visibility_call_parts(node)
        } else {
            None
        };
        if let Some((vname, vargs)) = &parts {
            let modifier = MODIFIERS.contains(&vname.as_str()) && !self.frame().singleton;
            let splat = vargs.iter().any(|a| a.as_splat_node().is_some());
            if vargs.is_empty() {
                // A bare toggle: only a direct one settles the running default.
                if let Some(f) = self.frames.last_mut() {
                    f.uncertain = !direct;
                }
            } else if splat {
                // `private(*names)` may be a bare toggle (`private(*[])`), so
                // the default after it is uncertain, and it may name any slot
                // recorded so far (`contest_class`): the wildcard slot.
                if let Some(f) = self.frames.last_mut() {
                    f.uncertain = true;
                }
                if modifier {
                    if let Some(owner) = self.owner() {
                        for o in &owner {
                            self.out.contested_visibilities.push((o.clone(), WILDCARD.to_string()));
                        }
                    }
                }
            }
            if modifier && !vargs.is_empty() {
                direct_modifier = direct;
                if let Some(owner) = self.owner() {
                    let mut contested: Vec<String> = Vec::new();
                    for a in vargs {
                        if let Some(def) = a.as_def_node() {
                            // `private def self.x` reaches an instance `x`, if one
                            // exists, in a way the walk cannot read.
                            if def.receiver().is_some() {
                                contested.push(constant_string(def.name().as_slice()));
                            }
                        } else if !direct {
                            if let Some(arr) = a.as_array_node() {
                                contested.extend(arr.elements().iter().filter_map(|e| {
                                    super::definitions::literal_symbol_or_string_name(&e)
                                }));
                            } else if let Some(lit) =
                                super::definitions::literal_symbol_or_string_name(a)
                            {
                                contested.push(lit);
                            }
                        }
                    }
                    for o in &owner {
                        for c in &contested {
                            self.out.contested_visibilities.push((o.clone(), c.clone()));
                        }
                    }
                }
            }
        } else if recv.is_none() && self.in_def == 0 && !direct && !self.frame().singleton {
            // An `attr_*` member written anywhere but a direct statement (or the
            // argument of a direct visibility call) holds a slot the port's
            // table does not record.
            let key = span_key(&n);
            if !self.recorded_arg_defs.contains(&key) {
                let members = super::definitions::attr_macro_members(node);
                if let Some(owner) = self.owner() {
                    for o in &owner {
                        for m in &members {
                            self.out.contested_visibilities.push((o.clone(), m.clone()));
                        }
                    }
                }
            }
        }
        // `record_hook_extends` (#2975/#1592): a DIRECT `base.extend(X)`
        // statement of an `included`/`prepended` hook body names a module
        // the hook's INCLUDER is extended with — the port's counterpart of
        // the `[ENVELOPE_HOOK_EXTEND_KIND]` edge. Only the BARE hook
        // parameter as the receiver and only constant arguments place; any
        // other spelling of the extend (chained, sent, conditional,
        // non-constant, block-nested) — and a `base.singleton_class.
        // include/prepend(M)`, a `base.send(:extend, M)` or a
        // `class_eval`-family block on the parameter — is the OPEN mark:
        // some module no name spells, exactly the reference's
        // `[ENVELOPE_HOOK_EXTEND_OPEN_KIND]` entry.
        if self.in_def == self.hook_frames.len() && self.in_def > 0 {
            let is_hook_param = |r: Option<&PrismNode<'_>>| {
                r.and_then(|r| r.as_local_variable_read_node()).is_some_and(|lv| {
                    self.hook_params.contains(&constant_string(lv.name().as_slice()))
                })
            };
            // A chained receiver `b.singleton_class` / `b.class` rooted at
            // the hook parameter.
            let hook_param_chained = |mut cur: Option<PrismNode<'_>>| {
                while let Some(c) = cur.as_ref().and_then(|c| c.as_call_node()) {
                    if c.arguments().is_some() {
                        return false;
                    }
                    match c.receiver() {
                        Some(next) => cur = Some(next),
                        None => return false,
                    }
                }
                is_hook_param(cur.as_ref())
            };
            let sent_extend = {
                let target = args
                    .first()
                    .and_then(|a| super::definitions::literal_symbol_or_string_name(a));
                matches!(name.as_str(), "send" | "public_send" | "__send__")
                    && target.as_deref() == Some("extend")
            };
            let rooted = if name == "extend" {
                is_hook_param(recv.as_ref())
            } else if sent_extend
                || matches!(
                    name.as_str(),
                    "include" | "prepend" | "class_eval" | "module_eval" | "class_exec" | "module_exec"
                )
            {
                is_hook_param(recv.as_ref()) || hook_param_chained(node.receiver())
            } else {
                false
            };
            if rooted {
                if let Some(f) = self.hook_frames.last() {
                    let consts: Vec<String> = args
                        .iter()
                        .skip(usize::from(sent_extend))
                        .filter_map(constant_path::qualified_name_or_nil)
                        .collect();
                    let placeable = name == "extend"
                        && is_hook_param(recv.as_ref())
                        && f.direct.contains(&span_key(&n))
                        && !f.exits.iter().any(|&off| off < span_key(&n).0)
                        && !args.is_empty()
                        && consts.len() == args.len();
                    if placeable {
                        self.out
                            .hook_extends
                            .push((f.owner.clone(), f.hook, consts));
                    } else {
                        self.out.hook_extends.push((
                            f.owner.clone(),
                            f.hook,
                            vec![WILDCARD.to_string()],
                        ));
                    }
                }
            }
        }
        // `record_concern_class_methods` (#2986/#3005/#2997): a module
        // body's concern blocks. `extend ActiveSupport::Concern` marks the
        // body a concern (read at the body's end, order-free, in
        // [`Census::declaration`]); a `class_methods do … end` block is a
        // `module_eval` of `Owner::ClassMethods` (every def of it lands
        // there, whether or not the body is a concern — an includer draws
        // it only through the concern's const_get edge); an
        // `included do … end` / `prepended do … end` block runs in the
        // INCLUDER's class body, so its `def self.x` defines there — filed
        // as the instance methods of an unspellable `Owner::<hook>`
        // module the includer's chain holds.
        if recv.is_none()
            && self.in_def == 0
            && direct
            && !self.frame().singleton
            && node.block().is_some()
            && matches!(name.as_str(), "class_methods" | "included" | "prepended")
        {
            let concern_block = node.block().and_then(|b| b.as_block_node());
            if let Some(owner) = self.owner() {
                if !owner.is_empty() {
                    let owner = owner.join("::");
                    let body = concern_block.as_ref().and_then(|b| b.body());
                    if name == "class_methods" {
                        if let Some(names) = body.as_ref().and_then(class_methods_def_names) {
                            if !names.is_empty() {
                                let synth = format!("{owner}::ClassMethods");
                                if let Some(nonpublic) =
                                    body.as_ref().and_then(class_methods_nonpublic_defs)
                                {
                                    for m in nonpublic {
                                        self.out
                                            .concern_block_nonpublic
                                            .push((synth.clone(), m));
                                    }
                                }
                                self.out.concern_blocks.push((synth, names));
                                if let Some(Some(c)) = self.concern_stack.last_mut() {
                                    c.class_methods = true;
                                }
                            }
                        }
                    } else if matches!(name.as_str(), "included" | "prepended") {
                        let hook_kind = if name == "included" {
                            HookExtendKind::Included
                        } else {
                            HookExtendKind::Prepended
                        };
                        if let Some(names) = body.and_then(|b| hook_block_def_names(&b)) {
                            let segment = format!("<{name}>");
                            if !names.is_empty() {
                                self.out
                                    .concern_blocks
                                    .push((format!("{owner}::{segment}"), names));
                                if let Some(Some(c)) = self.concern_stack.last_mut() {
                                    c.pending_hooks.push((
                                        hook_kind,
                                        vec![segment],
                                    ));
                                }
                            }
                        }
                        // `included do; extend(X) end` extends the includer
                        // like a hook body's `base.extend(X)`; only a
                        // concern's block runs, so defer until the body's
                        // `extend ActiveSupport::Concern` mark is known.
                        if let Some(block_body) =
                            concern_block.as_ref().and_then(|b| b.body())
                        {
                            let (targets, open) =
                                scan_hook_block_extends(&block_body, None, false);
                            if let Some(Some(c)) = self.concern_stack.last_mut() {
                                if !targets.is_empty() {
                                    c.pending_hooks.push((hook_kind, targets));
                                }
                                if open {
                                    c.pending_hooks
                                        .push((hook_kind, vec![WILDCARD.to_string()]));
                                }
                            }
                        }
                    }
                }
            }
        }
        // Issue #1282 — a module's `included` / `prepended` hook defined by
        // `define_singleton_method(:included) { |b| b.extend(X) }` (the
        // reference's `record_hook_definer_calls` / `record_hook_block`):
        // scan the block as a hook body. A call whose parameter or block is
        // not readable opens the hook (which hook definition Ruby keeps is
        // not a fact the tables can place).
        if recv.is_none()
            && self.in_def == 0
            && !self.frame().singleton
            && matches!(self.concern_stack.last(), Some(Some(_)))
            && name == "define_singleton_method"
        {
            if let Some(hook) = args
                .first()
                .and_then(super::definitions::literal_symbol_or_string_name)
                .filter(|h| matches!(h.as_str(), "included" | "prepended"))
            {
                if let Some(owner) = self.owner().filter(|o| !o.is_empty()) {
                    let owner = owner.join("::");
                    let hook_kind = if hook == "included" {
                        HookExtendKind::Included
                    } else {
                        HookExtendKind::Prepended
                    };
                    let block = node.block().and_then(|b| b.as_block_node());
                    let param = if direct && args.len() == 1 {
                        block.as_ref().and_then(hook_block_parameter)
                    } else {
                        None
                    };
                    if let (Some(param), Some(block)) = (param, block) {
                        let (targets, open) = block
                            .body()
                            .map(|b| scan_hook_block_extends(&b, Some(&param), true))
                            .unwrap_or_default();
                        if !targets.is_empty() {
                            self.out.hook_extends.push((owner.clone(), hook_kind, targets));
                        }
                        if open {
                            self.out.hook_extends.push((
                                owner,
                                hook_kind,
                                vec![WILDCARD.to_string()],
                            ));
                        }
                    } else {
                        self.out.hook_extends.push((
                            owner,
                            hook_kind,
                            vec![WILDCARD.to_string()],
                        ));
                    }
                }
            }
        }
        // The concern-body mark: a receiverless `extend
        // ActiveSupport::Concern` statement of a module body.
        if recv.is_none()
            && self.in_def == 0
            && name == "extend"
            && args
                .first()
                .and_then(|a| constant_path::qualified_name_or_nil(a))
                .is_some_and(|raw| raw.trim_start_matches("::") == "ActiveSupport::Concern")
        {
            if let Some(Some(c)) = self.concern_stack.last_mut() {
                c.concern = true;
            }
        }
        // `note_forwardable_extend` — every bare `extend Forwardable` /
        // `extend SingleForwardable` argument seen so far decides the side
        // of the ambiguous delegator spellings. `class << self` does not
        // need the note: every spelling there is singleton-side.
        if recv.is_none() && self.in_def == 0 && name == "extend" && !self.frame().singleton {
            if let Some(owner) = self.self_owner() {
                if !owner.is_empty() {
                    let extended = self
                        .forwardable_extends
                        .entry(owner.join("::"))
                        .or_default();
                    for a in &args {
                        match forwardable_extend_side(a) {
                            Some(ForwardableMacroSide::Instance) => extended.instance = true,
                            Some(ForwardableMacroSide::Singleton) => extended.singleton = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        if self.in_def == 0 && self.refine_depth == 0 && name == "define_singleton_method" {
            if let Some(r) = recv.as_ref() {
                if r.as_self_node().is_none() {
                    if let Some(raw) = constant_path::qualified_name_or_nil(r) {
                        if let Some(lit) = args
                            .first()
                            .and_then(super::definitions::literal_symbol_or_string_name)
                        {
                            let candidates = if constant_path::rooted(r) {
                                vec![raw]
                            } else {
                                self.candidates(&raw)
                            };
                            for c in candidates {
                                self.out
                                    .object_singleton_definers
                                    .push((c, lit.clone()));
                            }
                        }
                    }
                }
            }
        }
        if self.in_def == 0 && recv.as_ref().is_none_or(|r| r.as_self_node().is_some()) {
            self.note_self_nil_definers(&name, &args);
        }
        if self.in_def == 0
            && matches!(name.as_str(), "send" | "__send__" | "public_send")
            && recv.as_ref().is_none_or(|r| r.as_self_node().is_some())
            && args.len() >= 2
            && ["define_method", "nil?"].iter().zip(&args).all(|(want, a)| {
                super::definitions::literal_symbol_or_string_name(a).as_deref() == Some(*want)
            })
        {
            if let Some(owner) = self.self_owner() {
                if !owner.is_empty() {
                    self.out.nil_instance_definers.push(owner.join("::"));
                }
            }
        }
        // `record_forwardable_methods` (#2793): every delegator macro the
        // syntax recognises records its literal names on its own side, and
        // every computed name records the SIDELESS open-names mark. The
        // ambiguous spellings settle to singleton only inside `class <<
        // self` or when the body's extends are exactly SingleForwardable;
        // mixed Forwardable + SingleForwardable and no extend at all are
        // instance-side (their literal names keep a singleton typo firing,
        // while a computed one still opens both sides).
        if self.in_def == 0 {
            if let Some(delegation) = forwardable_delegation(node) {
                if let Some(owner) = self.self_owner() {
                    if !owner.is_empty() {
                        let extended = self
                            .forwardable_extends
                            .get(&owner.join("::"))
                            .copied()
                            .unwrap_or_default();
                        let singleton_side = if self.frame().singleton {
                            true
                        } else {
                            match delegation.side {
                                ForwardableMacroSide::Singleton => true,
                                ForwardableMacroSide::Instance => false,
                                ForwardableMacroSide::Ambiguous => {
                                    extended.singleton && !extended.instance
                                }
                            }
                        };
                        if !delegation.names.is_empty() {
                            let entry = (owner.join("::"), delegation.names.clone());
                            if singleton_side {
                                self.out.single_forwardable.push(entry);
                            } else {
                                self.out.instance_forwardable.push(entry);
                            }
                        }
                        if delegation.names.iter().any(|n| n == "nil?") {
                            let side = if singleton_side {
                                &mut self.out.nil_singleton_definers
                            } else {
                                &mut self.out.nil_instance_definers
                            };
                            side.push(owner.join("::"));
                        }
                        if delegation.open {
                            self.out.open_names.push((owner.join("::"), OpenNamesMark::Open));
                        }
                    }
                }
            }
        }
        // `ModuleFunctionState.extends_self?` — the extends table's reading
        // (#526): a bare receiverless `module_function` in a class/module
        // body makes the module extend itself, so every instance def it has
        // — before and after the call, whatever a later bare `public` says —
        // also answers on its singleton (`discovered_extends`'s "the module
        // itself for module_function"). A NAMED call is not a directive
        // here: its singleton copy is not modelled, and the reference keeps
        // firing (`module_function :q` + `Comparable.q`). The extends walk
        // (`walk_class_extends`) reaches the call in control flow, in a
        // `def` body (its `self` at invocation is the module) and in a
        // block that provably runs once with the body's `self`
        // (`runs_body_block_once?`: literal-receiver `tap`/`then`, a
        // non-empty literal Array/Hash iterator, a positive
        // `Integer#times`); not through any other block, an END body or a
        // `class << self` body.
        if recv.is_none()
            && name == "module_function"
            && args.is_empty()
            && self.ordinary_blocks == 0
            && !self.frame().singleton
        {
            if let Some(owner) = self.self_owner() {
                self.out.singleton_mixins.push((owner.clone(), owner.to_vec()));
            }
        }
        // `record_constant_singleton_definer` and the constant-receiver arm
        // of `record_open_define_method`: the methods walk cannot resolve a
        // constant receiver while censusing, so a computed definer marks
        // EVERY qualified name the spelling can denote from this lexical
        // prefix (over-marking only withholds a check). Literal constant
        // receiver names are already credited by the def-attribution walk.
        if self.in_def == 0 && computed_first_name(&args) {
            if let Some(r) = recv.as_ref() {
                if let Some(raw) = constant_path::qualified_name_or_nil(r) {
                    let candidates = if constant_path::rooted(r) {
                        vec![raw]
                    } else {
                        self.candidates(&raw)
                    };
                    let mark = if name == "define_singleton_method" {
                        Some(OpenNamesMark::Singleton)
                    } else if name == "define_method" {
                        Some(OpenNamesMark::Instance)
                    } else {
                        None
                    };
                    if let Some(mark) = mark {
                        for candidate in candidates {
                            self.out.open_names.push((candidate, mark));
                        }
                    }
                }
            }
        }
        // `record_open_singleton_definer` / `record_sent_define_method` /
        // the computed halves of `record_define_method` and
        // `record_attr_methods`: a computed definer on the lexical self
        // opens the side a literal definer there would write. In `class <<
        // self` that is the singleton side; outside it `define_method` and
        // `attr_*` open the instance side, while `define_singleton_method`
        // opens the singleton side (and inside `class << self` it defines
        // on the singleton's own singleton, which nothing names).
        let lexical_self_call =
            recv.is_none() || recv.as_ref().is_some_and(|r| r.as_self_node().is_some());
        if self.in_def == 0 && lexical_self_call {
            if let Some(owner) = self.self_owner() {
                if !owner.is_empty() {
                    let class_name = owner.join("::");
                    let side_mark = if self.frame().singleton {
                        OpenNamesMark::Singleton
                    } else {
                        OpenNamesMark::Instance
                    };
                    if name == "define_singleton_method"
                        && !self.frame().singleton
                        && computed_first_name(&args)
                    {
                        self.out.open_names.push((class_name.clone(), OpenNamesMark::Singleton));
                    }
                    if name == "define_method" && computed_first_name(&args) {
                        self.out.open_names.push((class_name.clone(), side_mark));
                    }
                    if matches!(name.as_str(), "send" | "__send__" | "public_send")
                        && args
                            .first()
                            .and_then(|a| super::definitions::literal_symbol_or_string_name(a))
                            .as_deref()
                            == Some("define_method")
                        && args.get(1..).is_some_and(|rest| computed_first_name(rest))
                    {
                        self.out.open_names.push((class_name.clone(), side_mark));
                    }
                    if attr_macro_kind(node).is_some() {
                        let skip = usize::from(matches!(
                            name.as_str(),
                            "send" | "__send__" | "public_send"
                        ));
                        if args
                            .iter()
                            .skip(skip)
                            .any(|a| super::definitions::literal_symbol_or_string_name(a).is_none())
                        {
                            self.out.open_names.push((class_name, side_mark));
                        }
                    }
                }
            }
        }
        self.record_mixin(&n, node);
        self.record_singleton_class_rewrite(&n, node);
        // `record_method_envelope_opaque` files the name on both sides even
        // inside `class << self`, so the macro table is side-agnostic here.
        if self.in_def == 0 {
            self.record_macro_names(node);
        }

        // A write rvalue's written cref belongs to THIS call's block —
        // capture it before the receiver/argument walk can hand the slot
        // to a write nested in the arguments.
        let rvalue_cref = if meta_new_call(node)
            && node.block().is_some_and(|b| b.as_block_node().is_some())
        {
            self.rvalue_cref.take()
        } else {
            None
        };

        // An eval block on an object the walk cannot name: in a hook, or
        // holding a mixin call, it reshapes the enclosing class.
        let block = node.block().and_then(|b| b.as_block_node());
        let eval = EVAL_CALLS.contains(&name.as_str());
        if eval {
            if let (Some(r), Some(b)) = (&recv, &block) {
                if r.as_self_node().is_none()
                    && constant_path::qualified_name_or_nil(r).is_none()
                    && (self.hook_receiver(r) || self.block_mixes_in(&b.as_node()))
                {
                    if let Some(owner) = self.owner() {
                        // `taint_opaque_eval` (#2991): the include side's SET
                        // is unknown only where the block may mix into the
                        // class itself — a hook's `base`, or a receiverless /
                        // `self.` include|prepend in the block of a receiver
                        // other than a `singleton_class` — the extend side
                        // keeps the wildcard.
                        let hook = self.hook_receiver(r);
                        let sc_eval = r
                            .as_call_node()
                            .is_some_and(|c| constant_string(c.name().as_slice()) == "singleton_class");
                        if hook || (!sc_eval && self.block_mixes_into_self(&b.as_node())) {
                            self.unnamed(owner.clone(), MixinSide::Include);
                        } else {
                            self.wildcard(owner.clone(), MixinSide::Include);
                        }
                        self.wildcard(owner, MixinSide::Extend);
                    }
                }
            }
        }

        if let Some(r) = &recv {
            self.visit(r);
        }
        if let Some(arguments) = node.arguments() {
            if direct_modifier {
                // The harvest records a direct visibility call's `def` and
                // `attr_*` arguments (`send(:private, …)`'s too).
                for a in &args {
                    if a.as_def_node().is_some() || a.as_call_node().is_some() {
                        self.recorded_arg_defs.insert(span_key(a));
                    }
                }
            }
            self.visit(&arguments.as_node());
        }
        let Some(blk) = node.block() else { return };
        let Some(b) = blk.as_block_node() else {
            self.visit(&blk);
            return;
        };
        // Which owner the block's `self` is.
        let recv_const = recv.as_ref().and_then(constant_path::qualified_name_or_nil);
        let meta_new = meta_new_call(node);
        let frame = if meta_new {
            // `meta_new_mixin_owner` — the block's `self` IS the written
            // class: `self_base` is the write's resolved owner
            // (`K = Class.new { class self::Y }` → `K::Y`), nil where the
            // write names nothing or the factory is anonymous (`self`
            // names nothing, so `self::` headers render lexically). The
            // block is that class's body for the mixin tables too —
            // `walk_includes_meta_new?` walks it with `current_class` =
            // `meta_owner`, so `include` inside files the written name.
            let self_base = rvalue_cref.as_ref().and_then(|(_, s)| s.clone());
            let opaque = self_base.is_none();
            let owner = self_base.clone().map(|b| vec![b]);
            Some(Frame {
                owner,
                singleton: false,
                uncertain: false,
                class_self: !module_new_call(&n),
                method_class: !module_new_call(&n),
                eval_owner: None,
                self_base,
                opaque,
            })
        } else if name == "define_method" {
            // Upstream `rebound_block_self` (`OPAQUE_SELF_BLOCK_CALLS`): a
            // `define_method` block is a METHOD body — its `self` is the
            // future instance, unnameable on ANY receiver — so an
            // `include` written in it records under nothing (no edge, no
            // taint), exactly as `self_owner()` answering `None` drops it.
            // The block's other arguments (a `->` lambda) keep the
            // enclosing `self`, as the reference's walk keeps them.
            // `method_body(parent, false)`'s `here` is `parent.instance`:
            // `CLASS` exactly where the parent's instance side is a class
            // (`method_class`), which a class's `class << self` keeps but a
            // module's does not.
            let class_self = self.frame().method_class;
            Some(Frame {
                owner: None,
                singleton: false,
                uncertain: false,
                class_self,
                method_class: false,
                eval_owner: None,
                self_base: None,
                opaque: true,
            })
        } else if eval
            && self.frame().singleton
            && recv.as_ref().is_none_or(|r| r.as_self_node().is_some())
        {
            // A bare / `self` eval block inside `class <<` does not rebind:
            // `eval_body_singleton?` keeps it the singleton's body
            // (`in_singleton_class && !eval_named_receiver?`), and the mixin
            // walk's `walk_singleton_class_includes` passes `current_class =
            // nil` with `singleton_self` set, so `rebound_block_self`
            // answers OPAQUE_SELF. Continuing the singleton frame gives both:
            // `def`s stay singleton-side, `include` files exactly as it does
            // directly in `class <<`, and a `self::` receiver stays opaque.
            let f = self.frame();
            Some(Frame {
                owner: f.owner.clone(),
                singleton: true,
                uncertain: false,
                class_self: f.class_self,
                method_class: f.class_self,
                eval_owner: f.eval_owner.clone(),
                self_base: None,
                opaque: true,
            })
        } else if eval {
            let instance_side = name == "instance_eval" || name == "instance_exec";
            let self_anchored_recv = recv
                .as_ref()
                .is_some_and(|r| constant_path::self_anchored(r));
            // `unnameable_self`: under an opaque rebound (`singleton_self`,
            // or an ownerless body under an unnameable cref) a `self::`
            // receiver answers OPAQUE_SELF rather than anchoring.
            let self_opaque = self.frame().opaque
                || (self.unnameable > 0 && self.frame().self_base.is_none());
            // `eval_receiver_self`'s `self::` arm: `prefix = self_prefix ||
            // qualified_prefix` — the rebound self's segments, else the
            // lexical prefix — plus the tail, a leading `Object` collapsed.
            let self_recv = if self_anchored_recv && !self_opaque {
                let tail = constant_path::qualified_name(recv.as_ref().unwrap())
                    .unwrap_or_default();
                let mut segs: Vec<String> = self
                    .frame()
                    .self_base
                    .clone()
                    .map(|b| b.split("::").map(str::to_string).collect())
                    .unwrap_or_else(|| self.lex_prefix.clone());
                segs.extend(tail.split("::").map(str::to_string));
                if segs.first().is_some_and(|s| s == "Object") {
                    segs.remove(0);
                }
                Some(segs.join("::"))
            } else {
                None
            };
            let (owner, eval_owner, self_base, opaque) = if self_anchored_recv {
                // `rebound` is the anchored name, or OPAQUE under an
                // opaque rebound — either way `include` inside attributes
                // to the named class or to nothing.
                let name = self_recv.clone().map(|n| vec![n]);
                (name.clone(), name, self_recv.clone(), self_recv.is_none())
            } else {
                let owner = match (&recv, &recv_const) {
                    (None, _) => self.owner(),
                    (Some(r), _) if r.as_self_node().is_some() => self.owner(),
                    (Some(_), Some(raw)) => Some(self.candidates(raw)),
                    _ => None,
                };
                // A bare / `self` receiver keeps the enclosing self, an
                // `instance_eval` frame's included.
                let eval_owner = match (&recv, &recv_const) {
                    (None, _) => self.self_owner(),
                    (Some(r), _) if r.as_self_node().is_some() => self.self_owner(),
                    _ => owner.clone(),
                };
                // `self_base` rides the rebound self too: a constant eval
                // receiver's AS-WRITTEN name, the enclosing frame's name
                // for a bare/`self` receiver, nil where the rebound is
                // opaque (a non-constant receiver — `child_unnameable`).
                let self_base = match (&recv, &recv_const) {
                    (None, _) => self.frame().self_base.clone(),
                    (Some(r), _) if r.as_self_node().is_some() => {
                        self.frame().self_base.clone()
                    }
                    (Some(_), Some(raw)) => Some(raw.clone()),
                    _ => None,
                };
                // A bare / `self` receiver does not rebind: the block keeps
                // the enclosing `unnameable_self` (`child_unnameable`).
                let opaque = match (&recv, &recv_const) {
                    (None, _) => self.frame().opaque,
                    (Some(r), _) if r.as_self_node().is_some() => self.frame().opaque,
                    (Some(_), None) => true,
                    (Some(_), Some(_)) => false,
                };
                (owner, eval_owner, self_base, opaque)
            };
            let owner = if instance_side { None } else { owner };
            // `eval_body`: a bare / `self` eval keeps the enclosing `here`;
            // a named receiver runs on a name or module, never CLASS.
            let self_call = recv
                .as_ref()
                .is_none_or(|r| r.as_self_node().is_some());
            let class_self = self_call && self.frame().class_self;
            Some(Frame {
                owner,
                singleton: false,
                uncertain: false,
                class_self,
                method_class: class_self,
                eval_owner,
                self_base,
                opaque,
            })
        } else {
            None
        };
        // `record_literal_target_refine`: a module body's (or top level's)
        // `refine(Const) { … }` body files its `def`s in the refinement table
        // and nowhere else, so hook evidence inside it must not reach the
        // module's class tables.
        let literal_refine = self.in_def == 0
            && name == "refine"
            && recv.as_ref().is_none_or(|r| r.as_self_node().is_some())
            && args.len() == 1
            && constant_path::qualified_name_or_nil(&args[0]).is_some()
            && self.refine_targets_here();
        let pushed = frame.is_some();
        if let Some(f) = frame {
            self.frames.push(f);
        } else if self.in_def == 0
            && self.is_direct(&node.as_node())
            && runs_body_block_once(&name, recv.as_ref(), &args)
        {
            // `runs_body_block_once?` — a block that provably runs once with
            // the body's `self` (literal-receiver `tap`/`then`, a non-empty
            // literal Array/Hash iterator, a positive `Integer#times`, an
            // Integer-literal Range iteration) is not an ordinary block: the
            // extends walk reaches a `module_function` written in one.
        } else {
            self.ordinary_blocks += 1;
        }
        // `collect_rvalue_declared_names` / `collect_declared_anonymous_factory?`:
        // a meta-new rvalue's block declares under the WRITTEN class
        // (`K = Class.new { class Y }` → `K::Y`); an anonymous factory
        // block's cref is unnameable FOR THE SCAN (`unnameable_cref`) —
        // while the mixin walk's cref flag passes through unchanged and a
        // `class Y` inside still names `Y` (`walk_includes_meta_new?`'s
        // `body_cref = singleton_cref`).
        let saved_decl = if meta_new {
            match rvalue_cref {
                Some((cref, _)) => {
                    Some(Some(std::mem::replace(&mut self.decl_prefix, cref)))
                }
                None => {
                    self.scan_unnameable += 1;
                    Some(None)
                }
            }
        } else {
            None
        };
        if literal_refine {
            self.refine_depth += 1;
        }
        ruby_prism::visit_block_node(self, &b);
        if literal_refine {
            self.refine_depth -= 1;
        }
        match saved_decl {
            Some(Some(s)) => self.decl_prefix = s,
            Some(None) => {
                self.scan_unnameable -= 1;
            }
            None => {}
        }
        if pushed {
            self.frames.pop();
        } else if !(self.in_def == 0
            && self.is_direct(&node.as_node())
            && runs_body_block_once(&name, recv.as_ref(), &args))
        {
            self.ordinary_blocks -= 1;
        }
    }

    // `collect_declared_constant_names`'s write arms — every constant-write
    // target shape feeds [`AncestryFacts::declared_names`], and a direct
    // meta-new rvalue hands its block the written cref
    // ([`Census::write_rvalue`]).

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        // `shadow_writes` (rigor-rs#666): a bare `X = v` writes the constant of
        // the enclosing header chain — non-memo, def-nested writes out of scope
        // exactly as C5's fold-discovery inclusion rule reads them.
        if self.in_def == 0 {
            let bare = constant_string(node.name().as_slice());
            if !bare.is_empty() {
                self.out.shadow_writes.push((self.prefix.clone(), bare));
            }
        }
        self.bare_write_visit(constant_string(node.name().as_slice()), true, &node.value());
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        self.bare_write_visit(constant_string(node.name().as_slice()), true, &node.value());
    }

    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        self.bare_write_visit(constant_string(node.name().as_slice()), false, &node.value());
    }

    fn visit_constant_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantOperatorWriteNode<'pr>,
    ) {
        self.bare_write_visit(constant_string(node.name().as_slice()), false, &node.value());
    }

    fn visit_constant_path_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathWriteNode<'pr>,
    ) {
        // A path-write (`Foo::X = v`, `::Foo::X = v`, `self::X = v`) writes
        // the constant of its OWN namespace: the written path minus the
        // last segment, rooted spellings anchored at the top level, a
        // `self::`-anchored one at the ENCLOSING module (`self` there is
        // the module, so `self::X` is `M::X`). A dynamic base renders
        // nothing strict here and counts nowhere.
        if self.in_def == 0 {
            let target = node.target().as_node();
            if constant_path::self_anchored(&target) {
                if let Some(chain) = ConstPathChain::collect(&target) {
                    let mut segs: Vec<String> = chain.segments().map(|(last, _)| last).collect();
                    if let Some(bare) = segs.pop() {
                        if !bare.is_empty() {
                            self.out.shadow_writes.push((self.prefix.clone(), bare));
                        }
                    }
                }
            } else if let Some(written) = constant_path::qualified_name_or_nil(&target) {
                let rooted = constant_path::rooted(&target);
                let segs: Vec<&str> = written.split("::").collect();
                if let Some((last, parents)) = segs.split_last() {
                    if !last.is_empty() && parents.iter().all(|s| !s.is_empty()) {
                        let ns = if rooted {
                            parents.iter().map(|s| s.to_string()).collect::<Vec<_>>()
                        } else {
                            let mut ns = self.prefix.clone();
                            ns.extend(parents.iter().map(|s| s.to_string()));
                            ns
                        };
                        self.out.shadow_writes.push((ns, (*last).to_string()));
                    }
                }
            }
        }
        let target = node.target();
        self.path_write_visit(&target.as_node(), true, &node.value());
    }

    fn visit_constant_path_or_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOrWriteNode<'pr>,
    ) {
        let target = node.target();
        self.path_write_visit(&target.as_node(), true, &node.value());
    }

    fn visit_constant_path_and_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathAndWriteNode<'pr>,
    ) {
        let target = node.target();
        self.path_write_visit(&target.as_node(), false, &node.value());
    }

    fn visit_constant_path_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>,
    ) {
        let target = node.target();
        self.path_write_visit(&target.as_node(), false, &node.value());
    }

    /// `ConstantTargetNode` — a bare `X` among `X, Y = 1, 2`'s targets.
    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        self.declared_bare_write(&constant_string(node.name().as_slice()));
    }
}

/// `meta_new_constant_rvalue?` — `Class`/`Module`/`Struct.new` or
/// `Data.define`, bare or `::`-rooted receiver.
fn meta_new_call(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = constant_string(call.name().as_slice());
    let recv_const = call
        .receiver()
        .and_then(|r| constant_path::qualified_name_or_nil(&r));
    match (recv_const.as_deref(), name.as_str()) {
        (Some("Class" | "::Class" | "Module" | "::Module"), "new") => true,
        (Some("Struct" | "::Struct"), "new") => struct_member_args(call),
        (Some("Data" | "::Data"), "define") => data_member_args(call),
        _ => false,
    }
}

/// `resolve_meta_factory_call` — unwraps nested single-parent `Class.new(…)`
/// calls to a root `Struct.new(…)` / `Data.define(…)`, matching the reference's
/// `record_meta_members` / `record_data_member_layout` guard. A nested wrapper
/// or factory block is declined because its methods belong to an intermediate
/// class.
fn resolve_meta_factory_call<'pr>(
    node: &PrismNode<'pr>,
    allow_outer_block: bool,
) -> Option<PrismNode<'pr>> {
    let mut current = node_copy(node);
    let mut wrapped = false;
    loop {
        let call = current.as_call_node()?;
        let name = constant_string(call.name().as_slice());
        let receiver = call
            .receiver()
            .and_then(|r| constant_path::qualified_name_or_nil(&r));
        let receiver = receiver.as_deref().map(|r| r.trim_start_matches("::"));
        if matches!(receiver, Some("Class")) && name == "new" {
            if (wrapped || !allow_outer_block) && call.block().is_some() {
                return None;
            }
            let args = call.arguments()?;
            let positional: Vec<PrismNode<'_>> = args.arguments().iter().collect();
            if positional.len() != 1 {
                return None;
            }
            current = node_copy(&positional[0]);
            wrapped = true;
            continue;
        }
        let is_struct =
            matches!(receiver, Some("Struct")) && name == "new" && struct_member_args(&call);
        let is_data =
            matches!(receiver, Some("Data")) && name == "define" && data_member_args(&call);
        if !is_struct && !is_data {
            return None;
        }
        if (wrapped || !allow_outer_block) && call.block().is_some() {
            return None;
        }
        return Some(current);
    }
}

/// The literal Symbol member names of a resolved `Data.define` / `Struct.new`
/// call (`meta_member_names`). A splatted argument contributes none; the
/// instance side is opened separately by [`meta_members_open_factory`].
fn meta_member_names(factory: &PrismNode<'_>) -> Vec<String> {
    let Some(call) = factory.as_call_node() else {
        return Vec::new();
    };
    let name = constant_string(call.name().as_slice());
    let receiver = call
        .receiver()
        .and_then(|r| constant_path::qualified_name_or_nil(&r));
    let receiver = receiver.as_deref().map(|r| r.trim_start_matches("::"));
    let mut positional: Vec<PrismNode<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    if matches!(receiver, Some("Struct")) && name == "new" {
        if positional
            .last()
            .is_some_and(|a| a.as_keyword_hash_node().is_some())
        {
            positional.pop();
        }
        if positional
            .first()
            .is_some_and(|a| a.as_string_node().is_some())
        {
            positional.remove(0);
        }
    }
    positional
        .iter()
        .filter_map(|a| {
            a.as_symbol_node()
                .map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())
        })
        .collect()
}

/// `record_meta_members`' member-list splat: whether `node` is a
/// `Struct.new` / `Data.define` factory (possibly wrapped in one
/// `Class.new(…)`, as the reference unwraps it) whose member list contains a
/// splat, so its members are unknown. `allow_outer_block` mirrors the
/// reference's flag: a class-header superclass declines a block form.
fn meta_members_open_factory(node: &PrismNode<'_>, allow_outer_block: bool) -> bool {
    let mut current = node_copy(node);
    let mut wrapped = false;
    loop {
        let Some(call) = current.as_call_node() else {
            return false;
        };
        let name = constant_string(call.name().as_slice());
        let receiver = call
            .receiver()
            .and_then(|r| constant_path::qualified_name_or_nil(&r));
        let receiver = receiver.as_deref().map(|r| r.trim_start_matches("::"));
        if matches!(receiver, Some("Class")) && name == "new" {
            if (wrapped || !allow_outer_block) && call.block().is_some() {
                return false;
            }
            let Some(args) = call.arguments() else {
                return false;
            };
            let positional: Vec<PrismNode<'_>> = args.arguments().iter().collect();
            if positional.len() != 1 {
                return false;
            }
            current = node_copy(&positional[0]);
            wrapped = true;
            continue;
        }
        let is_struct =
            matches!(receiver, Some("Struct")) && name == "new" && struct_member_args(&call);
        let is_data =
            matches!(receiver, Some("Data")) && name == "define" && data_member_args(&call);
        if !is_struct && !is_data {
            return false;
        }
        if (wrapped || !allow_outer_block) && call.block().is_some() {
            return false;
        }
        let Some(args) = call.arguments() else {
            return false;
        };
        let mut positional: Vec<PrismNode<'_>> = args.arguments().iter().collect();
        if is_struct
            && positional
                .last()
                .is_some_and(|a| a.as_keyword_hash_node().is_some())
        {
            positional.pop();
        }
        return positional
            .iter()
            .any(|a| a.as_splat_node().is_some());
    }
}

/// `AnonymousMetaClass.struct_class_name`: the leading String of a
/// `Struct.new("Named", …)` names `Struct::Named`.
fn meta_factory_named_struct(node: &PrismNode<'_>) -> Option<String> {
    let mut current = node_copy(node);
    loop {
        let call = current.as_call_node()?;
        let name = constant_string(call.name().as_slice());
        let receiver = call
            .receiver()
            .and_then(|r| constant_path::qualified_name_or_nil(&r));
        let receiver = receiver.as_deref().map(|r| r.trim_start_matches("::"));
        if matches!(receiver, Some("Class")) && name == "new" {
            let args = call.arguments()?;
            let positional: Vec<PrismNode<'_>> = args.arguments().iter().collect();
            if positional.len() != 1 {
                return None;
            }
            current = node_copy(&positional[0]);
            continue;
        }
        if !(matches!(receiver, Some("Struct")) && name == "new" && struct_member_args(&call)) {
            return None;
        }
        let args = call.arguments()?;
        let first = args.arguments().iter().next()?;
        let s = first.as_string_node()?;
        let raw = String::from_utf8_lossy(s.unescaped()).into_owned();
        let valid = raw
            .chars()
            .enumerate()
            .all(|(i, c)| {
                if i == 0 {
                    c.is_ascii_uppercase()
                } else {
                    c.is_ascii_alphanumeric() || c == '_'
                }
            })
            && !raw.is_empty();
        return valid.then(|| format!("Struct::{raw}"));
    }
}

/// A `Struct.new` / `Data.define` expression with a `:nil?` member, possibly
/// wrapped in `Class.new(…)` — `record_meta_members`' shapes.
fn nil_member_factory(node: &PrismNode<'_>) -> bool {
    let Some(call) = node.as_call_node() else {
        return false;
    };
    let receiver = call.receiver().and_then(|r| constant_path::qualified_name_or_nil(&r));
    let receiver = receiver.as_deref().map(|r| r.trim_start_matches("::"));
    let mut args = call.arguments().into_iter().flat_map(|a| a.arguments().iter());
    match (receiver, constant_string(call.name().as_slice()).as_str()) {
        (Some("Struct"), "new") | (Some("Data"), "define") => args.any(|a| {
            a.as_symbol_node().is_some()
                && super::definitions::literal_symbol_or_string_name(&a).as_deref() == Some("nil?")
        }),
        (Some("Class"), "new") => args.next().is_some_and(|a| nil_member_factory(&a)),
        _ => false,
    }
}

/// `meta_member_argument?`: a member-list entry is a `Symbol` or a `Splat`.
fn member_arg(node: &PrismNode<'_>) -> bool {
    node.as_symbol_node().is_some() || node.as_splat_node().is_some()
}

/// `struct_new_call?` argument shape: a non-empty positional list of
/// `Symbol`/`Splat` members after dropping an optional leading `String`
/// class-name argument and a trailing `KeywordHash` (`keyword_init:`).
/// `Struct.new()`, `Struct.new(1)` and friends are NOT meta-new — their
/// blocks walk generically.
fn struct_member_args(call: &ruby_prism::CallNode<'_>) -> bool {
    let Some(args) = call.arguments() else {
        return false;
    };
    let mut positional: Vec<PrismNode<'_>> = args.arguments().iter().collect();
    if positional
        .last()
        .is_some_and(|a| a.as_keyword_hash_node().is_some())
    {
        positional.pop();
    }
    // `return false if positional.nil? || positional.empty?` runs BEFORE
    // the leading-String drop: a lone `"Named"` still makes it meta.
    if positional.is_empty() {
        return false;
    }
    if positional
        .first()
        .is_some_and(|a| a.as_string_node().is_some())
    {
        positional.remove(0);
    }
    positional.iter().all(member_arg)
}

/// `data_define_call?` argument shape: every argument a `Symbol`/`Splat`
/// member (`Data.define()`'s empty list satisfies `all?`).
fn data_member_args(call: &ruby_prism::CallNode<'_>) -> bool {
    call.arguments()
        .map(|a| a.arguments().iter().all(|n| member_arg(&n)))
        .unwrap_or(true)
}

/// Spans of contribution nodes ADR-119 `Certainty` marks possible.
///
/// A node is certain when it executes whenever the file top level does.
/// This is not the ancestry `direct` set: a `begin` without `rescue`, the
/// arguments of a certain call, and a meta-new block body are certain, and
/// every other block is possible.
fn possible_contribution_spans(root: &PrismNode<'_>) -> HashSet<(usize, usize)> {
    let mut possible = HashSet::new();
    certainty_certain(root, &mut possible);
    possible
}

fn contribution_node(node: &PrismNode<'_>) -> bool {
    node.as_def_node().is_some()
        || node.as_alias_method_node().is_some()
        || node.as_undef_node().is_some()
        || node.as_call_node().is_some()
        || node.as_class_node().is_some()
        || node.as_constant_write_node().is_some()
        || node.as_constant_path_write_node().is_some()
        || node.as_constant_or_write_node().is_some()
        || node.as_constant_path_or_write_node().is_some()
}

fn possible_root(node: &PrismNode<'_>) -> bool {
    node.as_block_node().is_some()
        || node.as_lambda_node().is_some()
        || node.as_pre_execution_node().is_some()
        || node.as_post_execution_node().is_some()
        || node.as_rescue_modifier_node().is_some()
}

fn certainty_certain(node: &PrismNode<'_>, possible: &mut HashSet<(usize, usize)>) {
    if possible_root(node) {
        certainty_possible(node, possible);
        return;
    }
    if node.as_def_node().is_some() {
        return;
    }
    if let Some(n) = node.as_if_node() {
        certainty_branch(possible, Some(n.predicate()), n.statements(), n.subsequent());
        return;
    }
    if let Some(n) = node.as_unless_node() {
        certainty_branch(
            possible,
            Some(n.predicate()),
            n.statements(),
            n.else_clause().map(|e| e.as_node()),
        );
        return;
    }
    if let Some(n) = node.as_case_node() {
        certainty_case(possible, n.predicate(), &n.conditions(), n.else_clause());
        return;
    }
    if let Some(n) = node.as_case_match_node() {
        certainty_case(possible, n.predicate(), &n.conditions(), n.else_clause());
        return;
    }
    if let Some(n) = node.as_while_node() {
        certainty_branch(possible, Some(n.predicate()), n.statements(), None);
        return;
    }
    if let Some(n) = node.as_until_node() {
        certainty_branch(possible, Some(n.predicate()), n.statements(), None);
        return;
    }
    if let Some(n) = node.as_for_node() {
        certainty_certain(&n.collection(), possible);
        certainty_possible(&n.index(), possible);
        if let Some(s) = n.statements() {
            certainty_possible(&s.as_node(), possible);
        }
        return;
    }
    if let Some(n) = node.as_and_node() {
        certainty_certain(&n.left(), possible);
        certainty_possible(&n.right(), possible);
        return;
    }
    if let Some(n) = node.as_or_node() {
        certainty_certain(&n.left(), possible);
        certainty_possible(&n.right(), possible);
        return;
    }
    if let Some(n) = node.as_begin_node() {
        if n.rescue_clause().is_some() {
            for child in compact_children_visit(node) {
                certainty_possible(&child, possible);
            }
            return;
        }
        if let Some(s) = n.statements() {
            certainty_certain(&s.as_node(), possible);
        }
        if let Some(e) = n.else_clause() {
            certainty_possible(&e.as_node(), possible);
        }
        if let Some(e) = n.ensure_clause() {
            certainty_certain(&e.as_node(), possible);
        }
        return;
    }
    if let Some(call) = node.as_call_node() {
        certainty_call(&call, possible);
        return;
    }
    if certainty_meta_new_write(node, possible) {
        return;
    }
    for child in compact_children_visit(node) {
        certainty_certain(&child, possible);
    }
}

fn certainty_possible(node: &PrismNode<'_>, possible: &mut HashSet<(usize, usize)>) {
    if contribution_node(node) {
        possible.insert(span_key(node));
    }
    if node.as_def_node().is_some() {
        return;
    }
    for child in compact_children_visit(node) {
        certainty_possible(&child, possible);
    }
}

fn certainty_branch(
    possible: &mut HashSet<(usize, usize)>,
    first: Option<PrismNode<'_>>,
    statements: Option<ruby_prism::StatementsNode<'_>>,
    rest: Option<PrismNode<'_>>,
) {
    if let Some(first) = first {
        certainty_certain(&first, possible);
    }
    if let Some(statements) = statements {
        certainty_possible(&statements.as_node(), possible);
    }
    if let Some(rest) = rest {
        certainty_possible(&rest, possible);
    }
}

fn certainty_case(
    possible: &mut HashSet<(usize, usize)>,
    predicate: Option<PrismNode<'_>>,
    conditions: &ruby_prism::NodeList<'_>,
    else_clause: Option<ruby_prism::ElseNode<'_>>,
) {
    if let Some(predicate) = predicate {
        certainty_certain(&predicate, possible);
    }
    for clause in conditions.iter() {
        certainty_possible(&clause, possible);
    }
    if let Some(else_clause) = else_clause {
        certainty_possible(&else_clause.as_node(), possible);
    }
}

/// Receiver and arguments of a certain call run. A safe-navigation call may
/// skip its arguments. A meta-new block body runs as the new class's body.
fn certainty_call(call: &ruby_prism::CallNode<'_>, possible: &mut HashSet<(usize, usize)>) {
    if let Some(receiver) = call.receiver() {
        certainty_certain(&receiver, possible);
    }
    if call.is_safe_navigation() {
        if let Some(arguments) = call.arguments() {
            certainty_possible(&arguments.as_node(), possible);
        }
        if let Some(block) = call.block() {
            certainty_possible(&block, possible);
        }
        return;
    }
    if let Some(arguments) = call.arguments() {
        certainty_certain(&arguments.as_node(), possible);
    }
    let Some(block) = call.block() else {
        return;
    };
    if block.as_block_node().is_some() && factory_block_call(call) {
        if let Some(body) = block.as_block_node().and_then(|b| b.body()) {
            certainty_certain(&body, possible);
        }
    } else {
        certainty_certain(&block, possible);
    }
}

/// `Class.new` / `Module.new` / `Struct.new` / `Data.define` with a literal
/// block: the block is the new class's body (`AnonymousMetaClass.
/// block_form_receiver`). Argument shapes are not inspected.
fn factory_block_call(call: &ruby_prism::CallNode<'_>) -> bool {
    if call.block().and_then(|b| b.as_block_node()).is_none() {
        return false;
    }
    let Some(recv) = call.receiver() else {
        return false;
    };
    let Some(recv_name) = literal_factory_receiver(&recv) else {
        return false;
    };
    let name = constant_string(call.name().as_slice());
    matches!(
        (recv_name.as_str(), name.as_str()),
        ("Class", "new") | ("Module", "new") | ("Struct", "new") | ("Data", "define")
    )
}

/// A bare `Class` or `::Class`, not `Foo::Class`.
fn literal_factory_receiver(recv: &PrismNode<'_>) -> Option<String> {
    if let Some(read) = recv.as_constant_read_node() {
        return Some(constant_string(read.name().as_slice()));
    }
    let path = recv.as_constant_path_node()?;
    if path.parent().is_some() {
        return None;
    }
    Some(constant_string(path.name()?.as_slice()))
}

/// A meta-new constant write: the factory's receiver and arguments, and its
/// block body, are certain. `Const = Const || Class.new` and a `.freeze`
/// tail unwrap the same way `meta_new_block_call` does.
fn certainty_meta_new_write(node: &PrismNode<'_>, possible: &mut HashSet<(usize, usize)>) -> bool {
    let (written, mut value) = if let Some(w) = node.as_constant_write_node() {
        (constant_string(w.name().as_slice()), w.value())
    } else if let Some(w) = node.as_constant_or_write_node() {
        (constant_string(w.name().as_slice()), w.value())
    } else if let Some(w) = node.as_constant_path_write_node() {
        (
            constant_path::qualified_name_or_nil(&w.target().as_node()).unwrap_or_default(),
            w.value(),
        )
    } else if let Some(w) = node.as_constant_path_or_write_node() {
        (
            constant_path::qualified_name_or_nil(&w.target().as_node()).unwrap_or_default(),
            w.value(),
        )
    } else {
        return false;
    };
    if let Some(or) = value.as_or_node() {
        if !written.is_empty()
            && constant_path::qualified_name_or_nil(&or.left()).as_deref() == Some(written.as_str())
        {
            value = or.right();
        }
    }
    while let Some(call) = value.as_call_node() {
        if !(constant_string(call.name().as_slice()) == "freeze"
            && call.receiver().is_some()
            && call.arguments().is_none()
            && call.block().is_none()
            && !call.is_safe_navigation())
        {
            break;
        }
        let Some(receiver) = call.receiver() else {
            break;
        };
        value = receiver;
    }
    let Some(call) = value.as_call_node() else {
        return false;
    };
    if !factory_block_call(&call) {
        return false;
    }
    if let Some(receiver) = call.receiver() {
        certainty_certain(&receiver, possible);
    }
    if let Some(arguments) = call.arguments() {
        certainty_certain(&arguments.as_node(), possible);
    }
    if let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) {
        certainty_certain(&body, possible);
    }
    true
}

fn literal_name(node: &PrismNode<'_>) -> Option<String> {
    super::definitions::literal_symbol_or_string_name(node)
}

/// Collect the [`AncestryFacts`] of one file.
pub(crate) fn collect_ancestry_facts<'pr>(root: &PrismNode<'pr>) -> AncestryFacts {
    let mut c = Census {
        out: AncestryFacts::default(),
        program: node_copy(root),
        statement_bodies: HashMap::new(),
        constant_arguments: None,
        declaration_frames: Vec::new(),
        prefix: Vec::new(),
        frames: vec![Frame {
            owner: None,
            singleton: false,
            uncertain: false,
            class_self: false,
            method_class: false,
            eval_owner: None,
            self_base: None,
            opaque: false,
        }],
        direct: HashSet::new(),
        recorded_arg_defs: HashSet::new(),
        in_def: 0,
        decl_prefix: Vec::new(),
        lex_prefix: Vec::new(),
        unnameable: 0,
        scan_unnameable: 0,
        rvalue_cref: None,
        hook_params: Vec::new(),
        direct_includes: std::collections::HashMap::new(),
        main_self: HashSet::new(),
        ordinary_blocks: 0,
        hook_frames: Vec::new(),
        concern_stack: Vec::new(),
        forwardable_extends: std::collections::HashMap::new(),
        class_bodies: Vec::new(),
        class_body_calls: std::collections::HashMap::new(),
        class_bodies_read: 0,
        refine_depth: 0,
        possible_contributions: possible_contribution_spans(root),
    };
    c.visit(root);
    c.out.singleton_locals = super::singleton_locals::collect(root);
    c.out.envelopes = collect_mixin_marks(root);
    c.out
}

#[cfg(test)]
mod tests {
    use super::required_vendored_features as scan;

    /// The reference's `ANY_FEATURE` + `commented?`, probed row by row
    /// against `RequiredFeatures.features_of` (v0.4.6), reduced to first
    /// segments.
    #[test]
    fn required_segment_scan_matches_the_reference_any_feature() {
        use super::required_feature_segments as seg;
        let rows: &[(&[u8], &[&str])] = &[
            (b"require \"digest\"", &["digest"]),
            (b"require \"digest/sha2\"", &["digest"]),
            (b"\xc3\xa9require \"digest\"", &["digest"]),
            (b"require \"digest/\"", &[]),
            (b"x.require \"digest\"", &[]),
            (b"require \"set\"; require \"matrix\"", &["set", "matrix"]),
            (b"  # require 'digest'", &[]),
            (b"Kernel.require('digest')", &["digest"]),
            (b"require_relative 'digest'", &[]),
            (b"require 'digest\"", &[]),
        ];
        for (src, want) in rows {
            let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
            assert_eq!(seg(src), want, "{}", String::from_utf8_lossy(src));
        }
    }

    /// The reference's `RequiredFeatures::PATTERN` + `commented?`, row by row.
    #[test]
    fn required_feature_scan_matches_the_reference_pattern() {
        let yes: &[&[u8]] = &[
            b"require \"prime\"\n",
            b"require 'prime'",
            b"require('prime')",
            b"require ( \"prime\" )",
            b"Kernel.require 'prime'",
            b"p 1 # require \"prime\"\n",
            b"x = <<~R\n  require 'prime'\nR\n",
            b"  x; require \"prime\"",
        ];
        for src in yes {
            assert_eq!(scan(src), vec!["prime".to_string()], "{}", String::from_utf8_lossy(src));
        }
        let no: &[&[u8]] = &[
            b"# require \"prime\"\n",
            b"   # require 'prime'",
            b"require_relative 'prime'",
            b"obj.require 'prime'",
            b"$require 'prime'",
            b"require \"primes\"",
            b"require 'prime\"",
            b"send(:require, 'prime')",
            b"require(\n'prime')",
            b"prime = 1",
        ];
        for src in no {
            assert!(scan(src).is_empty(), "{}", String::from_utf8_lossy(src));
        }
    }

    fn ancestry_of(src: &str) -> super::AncestryFacts {
        let result = crate::parse(src.as_bytes());
        super::collect_ancestry_facts(&result.node())
    }

    /// Upstream v0.5.1 #3698 — a lexical `include` / `prepend` argument bound
    /// by a once-written constant of the same body expands to the references
    /// it stands for; every other shape keeps the argument.
    #[test]
    fn mixin_constant_arguments_expand_through_a_once_written_constant() {
        let facts = ancestry_of(
            "module Helper; def help = 1; end\nclass Inc\n  HELPER = Helper\n  include HELPER\n  def m = help.upcase\nend\n",
        );
        assert_eq!(
            facts.direct_mixins,
            vec![("Inc".to_string(), false, vec!["Helper".to_string()])],
            "bound={:?} unpos={:?} written={:?}",
            facts.bound_mixins,
            facts.unpositioned,
            facts.written_mixins
        );
        assert_eq!(
            facts.bound_mixins,
            vec![(vec!["Inc".to_string()], vec!["Helper".to_string()])]
        );

        let facts = ancestry_of(
            "module Loud; def shout = 1; end\nclass Inc\n  MODS = [Loud].freeze\n  include(*MODS)\n  def m = shout.upcase\nend\n",
        );
        assert_eq!(
            facts.direct_mixins,
            vec![("Inc".to_string(), false, vec!["Loud".to_string()])],
            "G2 bound={:?} unpos={:?} written={:?}",
            facts.bound_mixins,
            facts.unpositioned,
            facts.written_mixins
        );

        let facts = ancestry_of(
            "module A2; def a = 1; end\nmodule B2; def b = 2; end\nclass Inc\n  MODS = [A2, B2].freeze\n  include(*MODS)\n  def m = a.upcase\nend\n",
        );
        assert_eq!(
            facts.direct_mixins,
            vec![(
                "Inc".to_string(),
                false,
                vec!["A2".to_string(), "B2".to_string()]
            )],
            "G3 bound={:?} unpos={:?} written={:?}",
            facts.bound_mixins,
            facts.unpositioned,
            facts.written_mixins
        );
        assert_eq!(
            facts.bound_mixins,
            vec![(
                vec!["Inc".to_string()],
                vec!["A2".to_string(), "B2".to_string()]
            )]
        );

        let facts = ancestry_of(
            "module Helper; def a = 1; end\nclass Inc\n  H = Helper\n  include(H)\n  def m = a.upcase\nend\n",
        );
        assert_eq!(
            facts.direct_mixins,
            vec![("Inc".to_string(), false, vec!["Helper".to_string()])],
            "G4 bound={:?} unpos={:?} written={:?}",
            facts.bound_mixins,
            facts.unpositioned,
            facts.written_mixins
        );

        // `self.include H` and `send(:include, H)` are the same lexical call.
        for src in [
            "module Helper; end\nclass Inc\n  H = Helper\n  self.include H\nend\n",
            "module Helper; end\nclass Inc\n  H = Helper\n  send(:include, H)\nend\n",
        ] {
            let facts = ancestry_of(src);
            assert_eq!(
                facts.direct_mixins,
                vec![("Inc".to_string(), false, vec!["Helper".to_string()])],
                "{src}"
            );
        }
    }

    /// The reference's decline conditions: a constant not written once, a
    /// non-frozen / non-literal splat, a `::`-rooted reference, an edited
    /// constant, and an enclosing declaration rebinding the first segment
    /// all keep the argument as written.
    #[test]
    fn mixin_constant_arguments_decline_every_other_shape() {
        let declined: &[(&str, &str)] = &[
            (
                "double assigned",
                "module Helper; end\nclass Inc\n  H = Helper\n  H = Helper\n  include H\nend\n",
            ),
            (
                "non-frozen array",
                "module Loud; end\nclass Inc\n  MODS = [Loud]\n  include(*MODS)\nend\n",
            ),
            (
                "assigned after include",
                "module Helper; end\nclass Inc\n  include H\n  H = Helper\nend\n",
            ),
            (
                "non-constant rvalue",
                "class Inc\n  H = 42\n  include H\nend\n",
            ),
            (
                "rooted reference",
                "module Helper; end\nclass Inc\n  H = ::Helper\n  include H\nend\n",
            ),
            (
                "splat of a non-array",
                "module Helper; end\nclass Inc\n  H = Helper\n  include(*H)\nend\n",
            ),
            (
                "array with a non-constant element",
                "module Loud; end\nclass Inc\n  MODS = [Loud, x].freeze\n  include(*MODS)\nend\n",
            ),
            (
                "const_set of the name",
                "module Helper; end\nclass Inc\n  H = Helper\n  const_set(:H, Object)\n  include H\nend\n",
            ),
            (
                "reflective remove_const of the name",
                "module Helper; end\nclass Inc\n  H = Helper\n  send(:remove_const, :H)\n  include H\nend\n",
            ),
            (
                "computed const_set name",
                "module Helper; end\nclass Inc\n  H = Helper\n  const_set(name, Object)\n  include H\nend\n",
            ),
            (
                "enclosing declaration rebinds the first segment",
                "module Helper; end\nclass Inc\n  class Helper; end\n  H = Helper\n  include H\nend\n",
            ),
            (
                "outer enclosing declaration rebinds the first segment",
                "module Helper; end\nmodule Outer\n  class Helper; end\n  class Inc\n    H = Helper\n    include H\n  end\nend\n",
            ),
            (
                "or-write is not a plain write",
                "module Helper; end\nclass Inc\n  H ||= Helper\n  include H\nend\n",
            ),
        ];
        for (label, src) in declined {
            let facts = ancestry_of(src);
            let expanded = facts
                .direct_mixins
                .iter()
                .any(|(_, _, names)| names.iter().any(|n| n == "Helper" || n == "Loud"));
            assert!(!expanded, "{label} must not expand: {:?}", facts.direct_mixins);
            assert!(facts.bound_mixins.is_empty(), "{label} must not bind");
        }
    }

    fn contested(src: &str) -> Vec<(String, String)> {
        let result = crate::parse(src.as_bytes());
        super::collect_ancestry_facts(&result.node()).contested_envelopes
    }

    #[test]
    fn class_eval_define_method_contests_only_the_possible_name() {
        let rows = contested(
            "class X; class_eval { define_method(:foo) { 1 } }; def foo = 1; end\n",
        );
        assert!(rows.iter().any(|(o, m)| o == "X" && m == "foo"), "{rows:?}");
        let certain = contested("class X; define_method(:foo) { 1 }; def foo = 1; end\n");
        assert!(
            !certain.iter().any(|(o, m)| o == "X" && m == "foo"),
            "certain class-body define_method must not contest: {certain:?}"
        );
        let other = contested(
            "class Other; end\nclass X; Other.class_eval { define_method(:foo) { 1 } }; def foo = 1; end\n",
        );
        assert!(other.iter().any(|(o, m)| o == "Other" && m == "foo"), "{other:?}");
        assert!(!other.iter().any(|(o, m)| o == "X" && m == "foo"), "{other:?}");
        let computed = contested(
            "class X; class_eval { define_method(name) { 1 } }; def foo = 1; end\n",
        );
        assert!(!computed.iter().any(|(o, m)| o == "X" && m == "foo"), "{computed:?}");
        let rescued = contested(
            "class X; begin; define_method(:foo) { 1 }; rescue; end; def foo = 1; end\n",
        );
        assert!(rescued.iter().any(|(o, m)| o == "X" && m == "foo"), "{rescued:?}");
        let plain_begin =
            contested("class X; begin; define_method(:foo) { 1 }; end; def foo = 1; end\n");
        assert!(
            !plain_begin.iter().any(|(o, m)| o == "X" && m == "foo"),
            "begin without rescue is certain: {plain_begin:?}"
        );
        let self_eval = contested(
            "class X; self.class_eval { define_method(:foo) { 1 } }; def foo = 1; end\n",
        );
        assert!(self_eval.iter().any(|(o, m)| o == "X" && m == "foo"), "{self_eval:?}");
        let instance = contested(
            "class X; instance_eval { define_method(:foo) { 1 } }; def foo = 1; end\n",
        );
        assert!(instance.iter().any(|(o, m)| o == "X" && m == "foo"), "{instance:?}");
        let meta = contested(
            "X = Class.new do; define_method(:foo) { 1 }; def foo = 1; end\n",
        );
        assert!(
            !meta.iter().any(|(_, m)| m == "foo"),
            "meta-new block body is certain: {meta:?}"
        );
        let private_def = contested("class X; private define_method(:foo) { 1 }; def foo = 1; end\n");
        assert!(
            !private_def.iter().any(|(o, m)| o == "X" && m == "foo"),
            "private define_method is certain: {private_def:?}"
        );
    }

    fn program_stmt<'a>(result: &'a ruby_prism::ParseResult<'a>) -> ruby_prism::Node<'a> {
        result
            .node()
            .as_program_node()
            .expect("program")
            .statements()
            .body()
            .iter()
            .next()
            .expect("one statement")
    }

    /// Callers besides `main_self_visit` pass Call/Def/Parameters; emptying
    /// those dropped mixin-taint writes (PR #669 review).
    #[test]
    fn compact_children_of_a_call_with_block_includes_the_block() {
        let result = crate::parse(b"[1].each { m = :include }\n");
        let stmt = program_stmt(&result);
        assert!(stmt.as_call_node().is_some());
        let kids = super::compact_children(&stmt);
        assert!(
            kids.iter().any(|k| k.as_block_node().is_some()),
            "CallNode block must be a compact child (got {})",
            kids.len()
        );
    }

    #[test]
    fn compact_children_of_def_self_is_nonempty() {
        let result = crate::parse(b"def self.go\n  m = :extend\nend\n");
        let stmt = program_stmt(&result);
        assert!(stmt.as_def_node().is_some());
        let kids = super::compact_children(&stmt);
        assert!(
            !kids.is_empty(),
            "DefNode compact children must include the body"
        );
    }

    #[test]
    fn compact_children_of_if_still_reaches_the_then_call() {
        let result = crate::parse(b"foo if x\n");
        let stmt = program_stmt(&result);
        assert!(stmt.as_if_node().is_some());
        let kids = super::compact_children(&stmt);
        assert!(
            kids.iter().any(|k| k.as_call_node().is_some() || k.as_statements_node().is_some()),
            "IfNode compact children must include the then-arm (got {})",
            kids.len()
        );
    }
}

/// [`Census::add_declared`]'s prefix rule, kept from the per-prefix string
/// loop it replaces: the `::` separator is skipped while the running prefix
/// is still empty, so leading empty segments (`"::A::B"`) contribute `""`
/// once and the rest joins from its first non-empty segment (`"A"`,
/// `"A::B"` — never `"::A"`). Every later segment, empty ones included,
/// joins with `::` exactly as `split`/`join` round-trip, which is the
/// [`NameTrie`]'s own path rule.
fn insert_declared_prefixes(names: &mut NameTrie, qualified: &str) {
    let mut segs = qualified.split("::").peekable();
    if segs.peek() == Some(&"") {
        names.insert_under(NameTrie::ROOT, [""]);
        while segs.peek() == Some(&"") {
            segs.next();
        }
    }
    names.insert_under(NameTrie::ROOT, segs);
}

#[cfg(test)]
mod declared_prefix_tests {
    use super::{insert_declared_prefixes, NameTrie};
    use std::collections::HashSet;

    /// The string loop `insert_declared_prefixes` replaced (rigor-rs#914).
    fn legacy(set: &mut HashSet<String>, qualified: &str) {
        let mut prefix = String::new();
        for seg in qualified.split("::") {
            if !prefix.is_empty() {
                prefix.push_str("::");
            }
            prefix.push_str(seg);
            set.insert(prefix.clone());
        }
    }

    #[test]
    fn matches_the_legacy_prefix_loop() {
        let names = [
            "A::B::C", "::A::B", "::", "", "::::X", "Y::", "P::::Q", "Café::Bär", "A", "::Z",
        ];
        let probes = [
            "", "::", "A", "A::B", "A::B::C", "::A", "::A::B", "B", "X", "::X", "::::X", "Y",
            "Y::", "P", "P::", "P::::Q", "Café", "Café::Bär", "Z", "::Z", ":",
        ];
        let mut trie = NameTrie::default();
        let mut oracle = HashSet::new();
        for name in names {
            insert_declared_prefixes(&mut trie, name);
            legacy(&mut oracle, name);
            for p in probes {
                assert_eq!(trie.contains(p), oracle.contains(p), "after {name:?}: {p:?}");
            }
        }
    }
}
