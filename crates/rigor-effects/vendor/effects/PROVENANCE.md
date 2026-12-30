# Vendored effect catalogue — provenance

This tree holds the reference's `data/effects/` pin surface for the port
([ADR-0043](../../../../docs/adr/0043-effect-system-port-parity-model.md)):
`registry.yml` (the label vocabulary) and `core.yml` (the per-method catalogue)
copied VERBATIM from the pinned submodule, `object_effects.yml` copied VERBATIM
as a forward-staged snapshot from tag `v0.5.1` (absent at the pin), plus two
GENERATED files — `projections.yml` (the reference's own
`Rigor::Effects::ObjectEffects` projection dump) and `mutators.yml` (the
compatibility view of `core.yml`'s `mutators:` names). The first four are
embedded byte-for-byte with `include_str!` from `crates/rigor-effects/src/lib.rs`
(`REGISTRY_YML` / `CORE_YML` / `OBJECT_EFFECTS_YML` / `PROJECTIONS_YML` /
`MUTATORS_YML`) — no `build.rs`, no codegen — and parsed lazily on first use.

Never hand-edit any of them: the copies are **verbatim**, the derived files are
**generated**. A hand-edit fails `cargo test -p rigor-effects` on the digest
assertions below, and a drift against the source fails
`python3 harness/vendor_effects.py --check`.

## Contents

### `registry.yml` — the label vocabulary

- **Source path:** `reference/rigor/data/effects/registry.yml` — **the PINNED
  submodule**, not a local checkout.
- **Vendored:** 2026-09-09 at the `v0.3.8` pin (`ffb456b0`); was 2026-08-26 at
  `v0.3.4` (`b10bd5df`, sha256 `bb0eb3f0…`, 67 lines, 36 labels).
- **`sha256`** `4eefb74c3bbd9969ac5d600d83af050a3dde24aa4c781a1c997c7f8379d5af75`
  (95 lines, 4,115 bytes). Unchanged at the `v0.4.9` pin (`d4a04a50`).
- **What it is:** `vocabulary: 1`, **40 declared labels** in five commented
  groups (Steins v1 verbatim 25, Ruby's `mutate` leaves 3, proposed shared
  `io.db` leaves 3, Steins' `failure` / `failure.{environment,input,resource}` 4
  — registered at `v0.3.5` so a Steins policy parses, never produced, ADR-103
  WD16 — and application-meaning roots 5), an 11-root `descriptions:` block
  (new at `v0.3.5`, read only by `rigor effects --list-labels`), and an EMPTY
  `retired:` table — the rename/removal compatibility mechanism, present and
  unused at vocabulary 1. Loaded upstream by `Rigor::Effects::Registry.load_file`
  (`lib/rigor/effects/registry.rb:71`).

  **The load-bearing subtlety:** `Registry#known?` is the declared rows ∪ every
  ANCESTOR of a declared row (`registry.rb:161`). Four of the ten roots —
  `global`, `email`, `job`, `cache` — exist ONLY as implied ancestors; no row
  spells them. `core.yml`'s `global` posture emits the bare `global`, so a
  reader that validates the catalogue against the 40 declared rows alone
  **rejects the shipped catalogue.**

### `core.yml` — the per-method catalogue

- **Source path:** `reference/rigor/data/effects/core.yml` — the PINNED
  submodule.
- **Vendored:** 2026-09-25 at the upstream-master pin (`e59b7b89`); the delta
  from `v0.3.8` is three `why:` strings only (the `Object#instance_variable_set`
  ownership note, and the `Hash` / `String` postures citing the new
  `MutationClassifier::HASH_MUTATORS` / `StringMutation::MUTATORS` owners) — no
  row, label or posture moved, but the digest, and with it upstream's
  `Catalog#identity`, did. Was 2026-09-09 at the `v0.3.8` pin (`ffb456b0`,
  sha256 `651445b7…`); was 2026-08-26 at `v0.3.4` (`b10bd5df`, sha256
  `85778dd3…`, 843 lines, 80 classes / 420 rows). The `v0.3.4 → v0.3.8` delta is
  semantic, not cosmetic: `Socket` gains four singleton rows that DEMOTE
  `gethostname` / `getifaddrs` / `ip_address_list` from the `net` posture's
  `io.net` to plain `io` (#458 — a hostname lookup is not network traffic), and
  `Net::IMAP` / `Net::POP3` are new `net`-posture classes (#463).
- **`sha256`** `cbad6511fd1825bf770f5050eb36542cdc22271ac9bb373e0cf44b192fe367a3`
  (860 lines, 54,263 bytes). Unchanged at the `v0.4.9` pin (`d4a04a50`).
- **Upstream's own identity anchor:** `1:cbad6511fd1825bf770f5050eb36542cdc22271ac9bb373e0cf44b192fe367a3`
  (measured through the pinned Ruby loader, `Catalog.default.identity`).
  Upstream's effects cache keys on `Catalog#identity` = `schema:sha256(core.yml)`
  (`lib/rigor/effects/catalog.rb:158`) — i.e. **upstream already treats this
  file's digest as the catalogue's identity**, so the provenance anchor and
  upstream's invalidation key are one number. `Catalog::identity()` reproduces
  it, and a test asserts the string.
- **What it is:** `schema: 1`, `vocabulary: 1`, **14 `defaults:` postures**, a
  **34-name `universal:` list**, and **82 classes / 424 rows** (216 instance,
  208 singleton). Loaded upstream by `Rigor::Effects::Catalog.load_file`
  (`catalog.rb:122`).

  Two spellings a reader must not normalise away: an explicit `effects: []` (77
  rows) is NOT the same as having no row, and the `<<` selector is spelt
  `!!str "<<"` because a bare — even quoted — `<<` key is YAML's MERGE key,
  which a resolving loader would splice into the enclosing `methods:` map. Four
  rows depend on it (`IO`, `File`, `SizedQueue`, `Logger`).

### `object_effects.yml` — the object-effects table (FORWARD-STAGED)

- **Source tag:** `v0.5.1` in the pinned submodule's own object store — annotated
  tag object `baf2d416365b20b19be61cb36e4dd594e7dfade5`, commit
  `39fb67d80b97d044312c47961a9985a312dd8eba` (2026-12-21), path
  `data/effects/object_effects.yml`.
- **Why staged:** the pin stays `v0.4.9` (`d4a04a505a2e4534492027e9726c08bac9cfc3f5`);
  `data/effects/object_effects.yml` first lands between `v0.4.9` and `v0.5.0`
  (#3717). The oracle is never redirected to another checkout (`UPSTREAM.md`
  hazard 3), so the file is read with `git -C reference/rigor show` / `git
  archive` from the submodule's own store at `v0.5.1`.
- **`sha256`** `c961a00a325aae4800658d3742c18323d376ac3265fa428db1574e3968b34014`
  (1,072 lines, 72,907 bytes).
- **What it is:** `schema: 1`; `samples:` (`oracle`, `hand`); `ancestry:`;
  `positions:`; `generated:` (five generated-method rules); **390 instance rows
  + 9 singleton rows**; and the `projections:` definitions whose resolved values
  are `projections.yml`. The contract is upstream
  `docs/internal-spec/effect-summaries.md` § "The object-effects table".
- **Retiring the staging:** at the pin bump that brings `object_effects.yml`
  into `reference/rigor/data/effects/`, `harness/vendor_effects.py` switches to
  the pin automatically for this file and `projections.yml`; delete the staging
  note here and update `lib.rs`'s `STAGED_OBJECT_EFFECTS_TAG`.

### `projections.yml` — `ObjectEffects` projections (GENERATED)

- **How it is resolved (I12):** never by parsing Ruby or YAML source. The
  generator exports `lib/rigor/effects/object_effects.rb` and
  `data/effects/object_effects.yml` at `v0.5.1` into a temporary directory
  outside the submodule, then runs the reference's own
  `Rigor::Effects::ObjectEffects::TABLE` with an **explicit Ruby 4.0.5**
  (`/Users/megurine/.local/share/mise/installs/ruby/4.0.5/bin/ruby` in this
  environment; `RUBY=` overrides), from a fresh cwd outside `reference/rigor`
  and outside the export. The script verifies `RUBY_VERSION == "4.0.5"` and
  refuses a cwd inside either forbidden tree. Never run a bare `ruby` with cwd
  inside a `v0.5.x` tree/archive — its `.tool-versions` asks for Ruby 4.0.10
  (`UPSTREAM.md` / migration-plan hazard).
- **What it dumps:** every projection in `TABLE.projections` definition order —
  `name`, upstream `constant`, `shape` and canonical value — plus the 242
  lowercase row selectors (`vocabulary`). Values are canonical: sets and group
  sets sorted, arrays in source order, by-class/groups keys sorted, indexed
  positions sorted, arities as `"1..1"` / `"1.."` / `"1..2"`. Shapes: **55
  `set`, 17 `array`, 5 `by_class_set`, 3 `by_class`, 2 `by_class_indexed`, 1
  `groups`, 1 `indexed`, 1 `arities`** (85 total). The dump records
  `ruby_version: "4.0.5"`.
- **`sha256`** `d728b88772f5d9fb86c44b26e0a013250b432ed84fc9225e165c679586dc129a`
  (1,473 lines, 30,014 bytes).
- **Generated Rust tables:** `crates/rigor-parse/src/object_effects_tables.rs`
  is rendered from this dump — one `pub const` per projection (all 85, including
  absent/unconsumed ones), `SELECTOR_VOCABULARY`, `PROJECTION_NAMES`,
  `PROJECTION_CONSTANTS`, digests, and the derived unions `SHAPE_MUTATORS` (72)
  and `CONTENT_ADDERS` (11). `sha256`
  `e227b5ec49b13bbbcb9fccd9637cf36d3d5543a4c82f0b522c1d76fb31798caa`.
  `--check` compares its bytes too, so a hand-edit fails.

### `mutators.yml` — the by-reference mutator sets (GENERATED)

- **Source:** the `object_effects.yml` projections named by upstream's
  `Catalog::MUTATOR_SETS`: `array_mutators` (31), `hash_mutators` (20),
  `string_mutators` (42), and `set_mutators` (19, including #3594's
  `compare_by_identity` and `reset`). Upstream has no data file re-spelling
  these lists; the port needs their contents because a selector in its class's
  set is a receiver mutation on the ROW path AND the posture path
  (`catalog.rb:194`, `:253`).
- **`sha256`** `555648410601cdb44437523e306df85fe4e1f4f00d31c429a84d0471d40718bc`
  (137 lines, 3,117 bytes). This digests the GENERATOR'S OUTPUT: `--check`
  re-renders from `projections.yml` and compares bytes.
- **What it is:** `schema: 1` and four sets — **array 31**, **hash 20**,
  **string 42**, **set 19** — each with its projection + upstream constant in
  `from:`. Selectors are quoted: `<<`, `[]=`, `!` and the bang family are not
  plain YAML scalars.
- **Note on `set` at the pin:** `Catalog::MUTATOR_SETS` gains `"set"` and
  `mutators.yml` carries it, which is neutral at `v0.4.9` because the pin's
  `core.yml` names no `set` mutator set and no inference seam reads it. The
  port does **not** add `Some("Set")` to `ownership.rs` or a Set mutation seam
  in `rigor-infer`: reference `v0.4.9` has no `when "Set"` arm, so proving Set
  mutations would risk an effects OVER (I15). Wiring Set behavior waits for the
  pin bump.
- **Historical extraction hazard (retired):** the old generator parsed Ruby
  `%i[…]` literals; `[]=` spells a balanced `[` `]` inside the literal, and a
  regex stopping at the first `]` truncated `ARRAY_MUTATORS` at `fill`. The
  rebuilt generator asks `ObjectEffects` for projections instead — no Ruby
  literal parsing remains.

## The carve-outs — this copy is COMPLETE, not truncated

The data file deliberately does not re-spell two things, and a reader who sees
`mutators: array` with no selector list will otherwise assume the copy was cut
short. Both are **code, not data**; the second is out of ADR-0043's scope
entirely.

Slice 2 CLOSED the first of the three slice 1 recorded — the mutator sets, now
`mutators.yml` above. The set NAME is still what `core.yml` carries and what
`ClassEntry::mutator_set` reports; what changed is that the name is now
EXPANDED, so `Array#push` answers `mutates_receiver == true` as upstream does.

1. **The narrowing handler BODIES.** A row's `narrow:` names one of the **7**
   handlers in `Effects::Narrowing::HANDLERS`
   (`lib/rigor/effects/narrowing.rb:55`) — `kernel_open file_open
   pathname_open time_new random_new uri_open sql_verb`. `core.yml` uses **6**
   of them across **7** rows; `sql_verb` has no `core.yml` row at all and serves
   PLUGIN rows. This crate carries the handler NAMES (validated against that list
   at load, as upstream does) and none of the bodies, so `Catalog::lookup`
   answers a narrowed row's **unnarrowed** `effects:` — exactly upstream's own
   answer when it is handed no call node, and the sound upper bound the handler
   degrades to.

   Slice 2 implements the six bodies in `crates/rigor-cli/src/effects/`, not
   here, because they read a **Prism call node** and this crate depends on no
   crate of ours. `Catalog::resolve` is the seam: it hands the `Row` back
   un-collapsed so the consumer branches on `Row::narrow` itself. A consumer
   that reads `lookup` instead gets the parent label, which ADR-0043 § 2 grades
   as an OVER rather than as a coarser truth.
2. **The plugin effect layer.** `plugins/*/lib/rigor/plugin/*/effects.rb` (1,107
   lines across 9 Rails plugins) contributes its own rows, attributions, edges,
   entry-point presets and an `effect_labels:` root extension. It is the sole
   consumer of the 7th narrowing handler and of the `io.db.*` / `job.enqueue` /
   `email.send` / `cache.*` labels. ADR-0043 names it in no slice.

## Regenerate

**Re-sync at every pin bump** — `UPSTREAM.md` step 3, where this is the THIRD
pin-tracking surface alongside `crates/rigor-index/vendor/rbs/overlay/` and
`crates/rigor-index/vendor/plugins/`. The recorded cost of not doing so is not
hypothetical: the `activesupport-core-ext` copy sat unmoved for two months and
the drift was **10 live false positives** that neither sweep tool could see.

```sh
python3 harness/vendor_effects.py --check   # drift gate: exit 1 on ANY byte difference
python3 harness/vendor_effects.py           # re-vendor + regenerate all derived files
# explicit interpreter when the default probe cannot find it:
RUBY=/path/to/ruby-4.0.5/bin/ruby python3 harness/vendor_effects.py --check
```

At the `v0.4.9` pin `--check` verifies `registry.yml` / `core.yml` against the
pin (`d4a04a50`) and `object_effects.yml` / `projections.yml` against the staged
`v0.5.1` tag (an absent tag is a loud failure, never a skip), then re-renders
`mutators.yml` and `crates/rigor-parse/src/object_effects_tables.rs` in memory
and compares bytes. Once the pin carries `data/effects/object_effects.yml` the
staging branch retires and all files compare against the pin.

Then read the diff as a **semantic** change, not a copy. `retired:` gaining an
entry and a `vocabulary:` bumping are the two that can invalidate a committed
`.rigor-effects.yml`; a `schema:` bump changes the row grammar; and a re-audit
that moves `IO#write` from `io` to `io.fs.write` changes every summary with no
source change on either side. A `mutators.yml` / projection diff is the same
kind of event one layer down: a selector entering `ARRAY_MUTATORS` makes that
call a proven `mutate.*` in every project that makes it, so the generator
refuses to write a set whose size moved and the crate pins 31 / 20 / 42 / 19 in
a test.

The five CRuby oracles of upstream's `spec/rigor/effects/object_effects_oracle_spec.rb`
are **not runnable in the port** (no CRuby oracle in cargo tests); they stay a
bump-time reference ritual, while `crates/rigor-effects/tests/object_effects_table.rs`
ports the non-interpreter checks over these bytes and
`crates/rigor-effects/tests/object_effects_ratchet.rs` holds the source ratchet.

Never source this from a local rigor checkout — that is `UPSTREAM.md` hazard 3,
and the vendored plugin RBS is the recorded case of that hazard applied to a
file.

## What grades this tree

Four layers, and only the middle one is coverage-independent:

1. **The ported upstream data specs** — `crates/rigor-effects/tests/upstream_data_specs.rs`,
   a case-for-case port of upstream's `spec/rigor/effects/registry_data_spec.rb`
   and `catalog_data_spec.rb` over these bytes. The wholesale assertion is that
   every label all 424 rows and every posture can emit is in the grammar AND
   `Registry::known`.
2. **`harness/vendor_effects.py --check`** — byte-for-byte against the pinned
   submodule (and the staged `v0.5.1` snapshot while the pin is `v0.4.9`).
   Independent of what any corpus exercises, and the one that fails the instant
   the pin moves under an unchanged copy.
3. **The embedded-bytes digest assertion** — `src/lib.rs`'s
   `the_embedded_bytes_match_the_provenance_digests`, which catches a hand-edit
   of any of the five files under plain `cargo test`, in a checkout whose
   `reference/rigor` is empty. `mutators.rs`'s count test (31 / 20 / 42 / 19)
   sits beside it and is what a truncated extraction fails.
4. **The object-effects table and ratchet tests** —
   `crates/rigor-effects/tests/object_effects_table.rs` (schema, facets, 399
   rows, samples, projection names/constants/shapes/vocabulary, digests, exact
   generated-module equality) and
   `crates/rigor-effects/tests/object_effects_ratchet.rs` (exact per-file map of
   selector literals still outside the generated tables: 177 in 40 files,
   including #1473's equality-operator row in `optimistic_origin.rs`).

`harness/effects_diff.py` is the *behavioural* gate and grades **6 of the 420
rows (1.4 %)** today. It cannot be the drift gate, which is why layer 2 exists —
and slice 2's own composition probes (a scratch project measured against the
oracle, `docs/notes/20260826-effects-s2-impl.md`) exist for the same reason.
