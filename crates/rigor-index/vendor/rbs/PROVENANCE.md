# Vendored RBS signatures — provenance

This tree is the **exact** RBS signature set that `rigor-index` loads, vendored
into the repo so the analyzer is standalone (no runtime dependency on a local
`rbs` gem). It is embedded at build time by `crates/rigor-index/build.rs` and
ingested by `CoreData::load()` (`src/rbs.rs`) when `RIGOR_RBS_CORE_DIR` is unset.

- **Source gem:** `rbs-4.2.0`
- **Source path:** `/Users/megurine/.local/share/mise/installs/ruby/4.0.5/lib/ruby/gems/4.0.0/gems/rbs-4.2.0`
- **Vendored:** 2026-09-09 (was `rbs-4.1.1`, 2026-08-09; `rbs-4.1.0`, 2026-07-31;
  `rbs-4.0.3`, 2026-06-26 — bumped with the reference pin to `v0.3.8`, which
  follows rbs 4.2.0; the two pins must match). **The 4.1.1 → 4.2.0 step moves
  five files / 15 lines** and is a signature change, not a version-string one:
  `IO#putc` and `StringIO#putc` become two overloads (`(real) -> real |
  (String) -> String`), `ERB#initialize` / `#run` / `#def_method` /
  `.def_erb_method`, `Monitor#wait_for_cond` and
  `MonitorMixin::ConditionVariable#wait` / `#wait_until` / `#wait_while` get
  concrete returns where 4.1.1 had `untyped`, and `Singleton` gains an empty
  `SingletonInstanceMethods` module. `sig/shims/` is byte-identical, and so were
  4.1.1 → 4.1.3 (`diff -rq` over `core/`, `stdlib/`, `sig/shims/`: nothing).
  Before that, 4.1.0 → 4.1.1 was a no-op for this tree (`--check` exact on all
  174 `.rbs`).
- **What the set is:** the WHOLE `core/` directory ⊕ the `DEFAULT_LIBRARIES`
  stdlib set (`src/rbs.rs`) transitively closed over each lib's
  `manifest.yaml` `dependencies:` — i.e. byte-for-byte the set the old runtime
  path ingested. **Not** the entire `stdlib/` tree; only the loaded closure.
- **This is NOT byte-for-byte what the REFERENCE loads**, and the difference is
  load-bearing. `RBS::EnvironmentLoader#add(library:)` prefers an installed
  GEM's own `sig/` over `rbs`'s `stdlib/<lib>/` copy, so on a current Ruby the
  reference reads `bigdecimal-*/sig`, `base64-*/sig`, `mutex_m-*/sig`,
  `prism-*/sig` and `rbs-*/sig` where this tree carries the `rbs` stdlib copy
  (or nothing). Through the `v0.3.1` pin that asymmetry cost real signatures:
  `bigdecimal` made the reference load `BigMath` TWICE (gem + `stdlib/
  bigdecimal-math`), which collided and left the reference unable to build the
  definition at all, and the `rbs` gem's `sig/shims/{bundler,rubygems}.rbs`
  collided the same way with `data/vendored_gem_sigs/`.
  `UNBUILDABLE_DEFINITIONS` in `src/rbs.rs` mirrored all twelve casualties.
  **Upstream `v0.3.2` fixed every one** (#299/#300/#301), so that table is now
  EMPTY — but regenerate it with `harness/unbuildable_classes.rb --check`
  whenever this tree, the reference pin, or the host Ruby moves, **in the
  environment the gates run in**: the `BigMath` half depended on the host having
  the `bigdecimal` gem installed at all (measured on `v0.3.1`: without it the
  reference built `BigMath` and the set dropped from 12 entries to 11).
  [note](../../../../docs/notes/20260731-bigmath-ingestion-asymmetry.md),
  [note](../../../../docs/notes/20260809-repin-v032.md)

## Contents

- `core/` — all 89 `.rbs` from `…/rbs-4.2.0/core` (nested under `io/`,
  `enumerator/`, `object_space/`, `rbs/`, `rbs/unnamed/`, `rubygems/`). 4.1.0
  added three: `file_constants.rbs` and `file_stat.rbs` (`File` split out) and
  `rbs/ops.rbs`; 4.1.1 changed nothing here (byte-identical to 4.1.0); 4.2.0
  touches `io.rbs` only (`putc`).
- `stdlib/<lib>/0/…` — 49 libs (the resolved transitive closure), 85 `.rbs`
  total, each with its `manifest.yaml` preserved for auditability:
  `abbrev base64 benchmark bigdecimal bigdecimal-math cgi cgi-escape csv date
  dbm delegate did_you_mean digest erb etc fileutils find forwardable
  io-console ipaddr json logger monitor mutex_m objspace observable open-uri
  open3 optparse pathname pp prettyprint pstore psych random-formatter resolv
  securerandom shellwords singleton socket stringio strscan tempfile time
  timeout tmpdir tsort uri yaml`.
  - `DEFAULT_LIBRARIES` lists 51 names; `prism` and `rbs` ship RBS with their
    own gems (not in this stdlib tree) and are skipped silently, exactly as the
    runtime loader does. `dbm`, `psych`, `socket` are pulled in transitively via
    manifest dependencies (e.g. `yaml` ⇒ `psych`, `csv` ⇒ no new, `pstore` ⇒
    `digest`/`pstore` deps, `resolv` ⇒ `socket`).

- `overlay/` — **not from the rbs gem**. The reference's own supplementary
  signatures, copied from `reference/rigor/data/`:
  - `overlay/core_overlay/` ⇐ `data/core_overlay/` (28 files) — reopens core
    classes to add methods upstream RBS omits but every concrete value answers
    (`Numeric#to_f`, `Pathname`, `CSV`, `Psych`, `StringScanner`, `Resolv`;
    since the `e59b7b89` pin also `StringIO` including `Enumerable[String]`,
    `Enumerable#detect(ifnone)`'s fallback overloads, and the
    `Enumerator::Lazy` methods CRuby redefines to chain lazily). The `v0.5.1`
    pin added `io.rbs` (`RigorCoreOverlay::IOToPath` — `IO#to_path`, #3846),
    `json.rbs` (`RigorCoreOverlay::JSONStateHash` — `JSON::State#to_h` /
    `#to_hash`, #3846), `uri.rbs` (`RigorCoreOverlay::UriGenericToStr` —
    `URI::Generic#to_str`, #3846) and `range_percent.rbs` (`Range#%` yields
    untyped elements, #1712); it changed `enumerator.rbs` (`Enumerator::Lazy`
    notes + `with_index`, #3800), `psych.rbs` (comments only) and `range.rbs`
    (`Range#step` explicit-step arms). The three new classes account for the
    `RBS classes available` 1381 → 1384.
    **`hash_rbs3.rbs` is deliberately EXCLUDED**: the reference gates it to
    the rbs `< 4.0` line (`RbsLoader::RBS_LINE_CORE_OVERLAYS`, checked against
    the running `RBS::VERSION`), and this tree emulates rbs 4.2, which declares
    those `Hash#transform_keys` overloads upstream — the file's `| ...`
    continuation would load a second copy of them. rigor-rs loads every
    embedded overlay file unconditionally, so the gate is applied at copy time.
    Revisit only if the vendored rbs ever drops below 4.0. The other
    `RBS_LINE_CORE_OVERLAYS` rows are all satisfied on pinned rbs 4.2:
    `enumerator.rbs` and `psych.rbs` load under `< 4.3`, `range_percent.rbs`
    under `>= 3.6`. `LIBRARY_SUPPLEMENT_CORE_OVERLAYS` adds `uri.rbs` ⇒ `uri`
    and `json.rbs` ⇒ `json` (plus `resolv`/`strscan`/`bigdecimal`); every one
    of those libraries is in `DEFAULT_LIBRARIES` and in this tree, so the
    unconditional load is the oracle's set.
  - `overlay/vendored_gem_sigs/<gem>/` ⇐ `data/vendored_gem_sigs/<gem>/`
    (12 gems) — signatures for gems whose own RBS is missing or incomplete
    (`ast bcrypt bundler cgi did_you_mean idn-ruby mysql2 nokogiri pg racc redis
    rubygems`, plus the `*_extras.rbs` supplements). `racc` arrived with the
    `v0.3.2` pin and is not optional: `nokogiri.rbs` declares
    `Nokogiri::CSS::Parser < Racc::Parser`, and a declared superclass with no
    declaration anywhere took that whole definition down (upstream #299).
    `prime/` (upstream v0.4.2, #1700/#1701) is deliberately NOT copied: the
    reference loads it only when an analysed file's text requires `"prime"`
    (`Environment::RequiredFeatures`, plus the `singleton` library supplement),
    and stays lenient on an unknown `Prime` / `Integer#prime?` otherwise, so an
    unconditional copy would fire where it is silent. The port mirrors the gate
    as a decline instead: `AncestryFacts::required_features` scans each file
    with the reference's `PATTERN`, and the driver drops `call.undefined-method`
    on the four `Integer` names `integer-extension.rbs` declares wherever a
    file requires it (coverage: the reference's checks against those
    signatures, e.g. `12.prime?(1)`'s wrong-arity, stay unported).
  - `overlay/rbs_shims/` ⇐ the **rbs GEM's** `sig/shims/` (`bundler.rbs`,
    `rubygems.rbs`, `enumerable.rbs`) — the one place this tree deliberately
    reaches into the `rbs` gem's own `sig/`, and the `v0.3.2` pin is what forced
    it. Upstream #300/#301 rewrote `data/vendored_gem_sigs/{bundler,rubygems}/`
    to STOP re-declaring anything these shims already declare (a duplicate
    raised `DuplicatedMethodDefinitionError` and collapsed the whole class).
    The reference still reads the shims — `rbs` is in `DEFAULT_LIBRARIES`, so its
    whole `sig/` tree loads on every run — so after that rewrite the shims are
    the ONLY declaration site for e.g. `Bundler.definition`,
    `Bundler.default_lockfile`, `Bundler::Definition#lockfile`,
    `Gem::Specification#name`. Without this copy rigor-rs's surface is strictly
    weaker than the oracle's and it witnesses those methods absent: measured
    2026-08-09, `Bundler.definition` and `Bundler.default_lockfile` were two
    live false positives that the 9204-file sweep does not reach (no corpus file
    calls them). Only `sig/shims/` is copied, never the rest of the gem's
    `sig/` — the whole tree would drag `RBS::*` into `knows_class`, the failure
    mode recorded for the `prism` supplement below.

  The reference loads BOTH in every run (`rbs_loader.rb`:
  `vendored_gem_sig_paths` then `core_overlay_sig_paths`, after the upstream
  set), so anything they declare is part of the ORACLE's surface. Since `v0.3.2`
  a few of those files are GATED on their library actually resolving
  (`LIBRARY_SUPPLEMENT_CORE_OVERLAYS` = `resolv.rbs`⇒`resolv`,
  `string_scanner.rbs`⇒`strscan`; `LIBRARY_SUPPLEMENT_VENDORED_DIRS` =
  `cgi`⇒`cgi`, `prism`⇒`prism`) because each carries an `| ...` overload
  continuation or a mixin that explodes with no base declaration. Every gating
  library except `prism` is in `DEFAULT_LIBRARIES` and in this tree, so the
  gates are all satisfied here and the loaded set is unchanged. Not vendoring
  them made rigor-rs's surface strictly weaker than the oracle's and produced
  false positives on methods the oracle resolves — measured on rigor-survey:
  `::DidYouMean.formatter`, which `data/vendored_gem_sigs/did_you_mean/` adds
  and upstream RBS does not declare. `ingest_embedded` loads `overlay/` LAST,
  mirroring the reference's order so an upstream declaration always wins.

  **`nokogiri/nokogiri.rbs` opens with a `class Object` REOPEN** (`def
  Nokogiri:`) — the only one in the whole `data/` tree, and the load-bearing
  reason the copy is not optional: it puts the method on EVERY receiver, so
  deleting it costs three `call.undefined-method` false positives (`"abc"`, `1`,
  `Object.new`) plus a `call.unresolved-toplevel` on the bare `Nokogiri(…)`
  form. Fixture 80 guards it; the whole `Object#`-level conversion-function
  family is swept in
  [this note](../../../../docs/notes/20260801-nokogiri-ingestion-asymmetry-closed.md).

  **`prism` is deliberately EXCLUDED** from the copy. Its file is a *supplement*
  (`prism_supplement.rbs`) to the prism gem's own `sig/`, which the reference
  loads via `DEFAULT_LIBRARIES` but this tree does not vendor (prism ships RBS
  with its own gem — see the note above). Loading the supplement alone declares
  `module Prism` without the gem's `Prism.parse`, which turns a class rigor-rs
  used to be silent about into a witnessed-absent one: 8 fresh
  `call.undefined-method` false positives on `Prism.parse` across
  rigor-survey `dependabot-core` and `rdoc-7.2.0` when it was included. A
  supplement is only safe here when the set it supplements is also vendored.

## Regenerate

`harness/vendor_rbs.py` IS the recipe — the prose version below used to be
executed by hand, which is how a refresh silently drifts:

```sh
python3 harness/vendor_rbs.py <rbs-gem-root>            # rewrite this tree
python3 harness/vendor_rbs.py <rbs-gem-root> --check    # verify, write nothing
```

It reads `DEFAULT_LIBRARIES` out of `src/rbs.rs` (one source of truth), copies
the whole `core/`, closes the library set transitively over each
`stdlib/<lib>/0/manifest.yaml`'s `dependencies:`, and carries `overlay/` +
this file across untouched. `--check` regenerates into a temp dir and diffs
against the committed tree — run it against the source gem named above and it
must report an exact match. Update this file's source version/path/date by hand
after a real bump.

Because the script does NOT touch `overlay/`, a REFERENCE-pin bump needs that
half re-synced by hand, and it moves independently of the rbs version — the
`v0.3.1 → v0.3.2` bump left `core/` + `stdlib/` byte-identical while rewriting
five overlay files and adding two directories.

> The `v0.3.2 → v0.3.4` re-pin (2026-08-23) moved **neither** half: rbs stayed
> 4.1.1 (`--check` exact on all 174 `.rbs`) and `diff -r` over both `data/`
> halves came back clean in both directions, the only "Only in reference" lines
> being the two deliberate omissions (`README.md`, `prism/`). Upstream's `data/`
> churn that release was all in `builtins/ruby_core/` (the offline purity
> catalog, which this port has no equivalent of) and the new `effects/` tree.
> Run the `diff -r` anyway — a clean result is a measurement, and it took one
> command; [note](../../../../docs/notes/20260823-repin-v034.md).

```sh
rsync -a --delete --exclude README.md --exclude hash_rbs3.rbs \
  reference/rigor/data/core_overlay/ \
  crates/rigor-index/vendor/rbs/overlay/core_overlay/
rsync -a --delete --exclude README.md --exclude prism/ --exclude prime/ \
  reference/rigor/data/vendored_gem_sigs/ \
  crates/rigor-index/vendor/rbs/overlay/vendored_gem_sigs/
cp "$(gem env gemdir)"/gems/rbs-<version>/sig/shims/*.rbs \
  crates/rigor-index/vendor/rbs/overlay/rbs_shims/
```

Then `diff -r` both `data/` halves against the copies: an "Only in reference"
line is a new file to consider, and the `prism/`, `prime/` and `hash_rbs3.rbs`
exclusions are the three deliberate omissions (plus the `README.md`s).

**`rsync -a` preserves the SOURCE mtimes, and `build.rs` only re-embeds on
`cargo:rerun-if-changed=vendor/rbs`.** A file added with an mtime older than the
last build (the submodule checkout was earlier that day) does NOT trigger a
rebuild: the binary keeps the old embedded set and every probe of the new
surface still shows the pre-sync behaviour. `touch` the copied files (or
`cargo clean -p rigor-index`) before building — measured at the `e59b7b89`
re-sync, where the first post-rsync build silently embedded none of the three
new files.

The closure is computed exactly as `CoreData::load()` does. Note that the
manifest set is NOT stable across rbs versions (4.1.0 gave `tempfile` its first
`manifest.yaml`), so a refresh must recompute the closure rather than copy the
previous file list.

At runtime the *resolved file list* is embedded directly (see `build.rs` →
`$OUT_DIR/embedded_rbs.rs`), so the `manifest.yaml` files here are for
audit/reproducibility only — they are not parsed in the embedded path.
