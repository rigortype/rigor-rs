# Upstream pin

rigor-rs is a port of the Ruby **Rigor** reference implementation
([`rigortype/rigor`](https://github.com/rigortype/rigor)). The reference is the
parity oracle ([ADR-0002](docs/adr/0002-diagnostic-set-parity.md)): for a given
input, rigor-rs's `(rule id, location)` diagnostic set must match the reference's
(message wording may improve; the set must match).

To make that comparison **reproducible**, the reference is pinned as a git
submodule rather than tracked against a drifting local checkout.

## Pinned version

| | |
|---|---|
| Upstream repo | `git@github.com:rigortype/rigor.git` |
| Submodule path | `reference/rigor` |
| **Pinned ref** | **`v0.5.1`** (2026-12-21) |
| Commit | `39fb67d80` |

> **`v0.4.9 → v0.5.1` (2027-01-01): 1,875 commits, +154,593 / −13,776.**
> Upstream ratified ADRs 133–141 and landed the first slices of each; the
> check-visible families are the mutable-value floor (ADR-135), the raise-edge
> identity kernel (ADR-139), the certainty gate (ADR-101 amendment), the
> class-mixed mark, and the built-in inline-RBS reader (ADR-141, on by default
> via `rbs` ≥ 4.1). rbs stays 4.2.0 / prism 1.9.0. The ritual moved: four new
> and three changed `core_overlay/` files, the effects catalogue to vocabulary
> 2 (`registry.yml` 95 → 142 lines, `core.yml` 860 → 904), and comment-only
> changes to the ActiveSupport plugin sig; capability roles and the vendored
> gem sigs are byte-identical. `object_effects.yml` and `projections.yml`
> already matched (Phase 2.3 forward-staged them), so the staging branch in
> `vendor_effects.py` is retired at this pin. The 210-fixture snapshot has
> 1,591 error/warning rows (17 files change: +2 / −23 / 6 message drifts). The
> pin PR carries the N7 effects-v2 port and default-on, `suppression.unused`,
> config `lsp:`/`effects.lsp`/graduated bleeding-edge id, the CLI/explain text
> flips, `sig-gen` #3887 + exit 64, the 2.13 flip ports (#3838/#3848), the
> #3860 quarantine-row flip, and the snapshot re-baseline. See the
> [note](docs/notes/20270101-repin-v051.md).

> **`v0.4.8 → v0.4.9` (2026-12-25): 606 commits.** Nothing vendored moved and
> every ritual check is a no-op; no check-rule message or rule ID changed.
> Upstream's ADR-116 split `check_rules.rb`, `scope_indexer.rb`,
> `method_dispatcher.rb`, `expression_typer.rb`, `configuration.rb`,
> `narrowing.rb` and `statement_evaluator.rb` into per-concern files, so
> **every `file.rb:NNN` cite into them is stale** (upstream's
> `docs/agents/code-map.md` has the new homes). The raw bump left 5 fixture
> FPs in 3 fixtures and **0 sweep FPs** (1925 / 2355 matched, 430 gaps): the
> per-member shape read (#3328, which retracts the port's #770 / #863
> envelope) and the unspelled mutation (#3347). The fragment probe found five
> more families the sweep cannot see: #3477, #3384, #3256, #3446, #3264.
> #3328, #3477, #3384, #3256 and the decided half of #3446 are ports;
> **#3347, #3264 and the undecided half of #3446 are declines**, which skip
> rows the reference still reports, and **false positives remain**: 13
> #3347 shapes the decline is too narrow for, and an exhaustive `case` whose
> subject is typed by project `sig/`. The first cut of two
> declines was too wide and only the review's probes showed it: the sweep
> loses no row to any of them. Fixtures 193–202 hold the controls. See the
> [note](docs/notes/20261225-repin-v049.md).

> **`v0.4.7 → v0.4.8` (2026-11-15): 1,504 commits, the largest delta yet — WIP.**
> `core_overlay/bigdecimal.rbs` is new (#2969), `resolv.rbs` gained `singleton(T)`
> overloads, and the ActiveSupport plugin sig grew `NumericWithFormat#to_fs`
> (#2918); vendored gem sigs, capability roles and the effects catalogue are
> byte-identical. The oracle now needs **ruby >= 4.0** (gemspec floor) plus host
> gems `rbs 4.2.0`, `prism 1.9.0`, `language_server-protocol`, `bigdecimal 4.1.3`.
> The raw bump left 4 fixture FPs in 2 fixtures: the `main.include` reading
> widened (#2995/#3004/#3007 — `self.include`, send spellings except
> `public_send`, control-flow/def/value-position/iterator-block includes all
> count) — **ported** in `ancestry_facts.rs` — and the alias-mutation floor
> (#2677) — **copy-link slice ported** in `flow_writes`/`flow_eval`
> (element/ivar/argument/foreign links + the gradual `widen_store` answer open
> at rigor-rs#600). Fixture gate: **0 unregistered, 959/1063 matched.** The
> sweep was not run (no corpora on the bump host). See the
> [note](docs/notes/20261115-repin-v048.md).

> **`v0.4.6 → v0.4.7` (2026-11-05): 909 commits, step eight (last).** Re-vendored
> `vendored_gem_sigs/{bundler,rubygems}` and the ActiveSupport plugin sig. The raw bump
> left 4 fixture FPs and 6 sweep FPs (`Regexp.last_match` in `scan`/`gsub` blocks, #2468;
> a callee-mutated hash, ADR-127). Investigators found 11 more families. All were ported,
> with three implementers working in parallel, to 0 FP. See the
> [note](docs/notes/20261105-repin-v047.md).

> **`v0.4.5 → v0.4.6` (2026-11-05): 459 commits, step seven.** Nothing vendored
> moved. The raw bump left 1 fixture FP (#2264) and 179,407 sweep FPs: mail and
> dependabot `call.unresolved-toplevel` inside blocks a project `method_missing` may
> rebind (#2183), and net-ssh's singleton-side `IO` taint (#2269). Eight families were
> ported, all to 0 FP. See the [note](docs/notes/20261105-repin-v046.md).

> **`v0.4.4 → v0.4.5` (2026-11-04): 402 commits, step six.** Nothing vendored
> moved. The raw bump left 4 fixture FPs (#2055 module_function private copy, #2036
> `when`-test writes) and 0 sweep FPs. The fragment probe found five more families,
> all ported: core receivers the program may answer (#2086), definers that replace a
> `def` (#2003), `self.attr_*` / `send(:attr_*)` (#2120), singleton rewrites (#2045), and
> the `severity_overrides` warnings (#2000). The `pre_eval:` reach is in #472. See the
> [note](docs/notes/20261104-repin-v045.md).

> **`v0.4.3 → v0.4.4` (2026-11-04): 248 commits, step five.** `core_overlay/ostruct.rbs`
> is vendored. Raw: 0 fixture FPs and 0 sweep FPs, MATCHED unchanged. The fragment
> probe found five gate-invisible families, all ported: OpenStruct as an open receiver
> (#1982), wrapped `private def` visibility (#1819), `when`-condition writes in a
> value-position `case` (#1961), `disable: [all]` covering `pre-eval.*` (#1948, which
> reverses v0.4.3's F4), and plugin qualified-ID `disable:` (#1953). See the
> [note](docs/notes/20261104-repin-v044.md).

> **`v0.4.2 → v0.4.3` (2026-11-04): 221 commits, step four.** Nothing vendored
> moved. Raw: 0 fixture FPs and 2 sweep FPs. Both were `unless flag` in an
> `ensure` where the body writes the flag (#1837: rescue/ensure clauses read
> body-written locals as untyped). The fragment probe added three gate-invisible
> families, all ported: refinements of `Object`/`Module`/`Kernel` reaching
> class-object calls (#1836), relative `exclude:` globs applying to configured
> `paths:` (#1858, a rewrite of every subcommand's file set), and `disable:`
> covering `pre-eval.*` (#1892). See the [note](docs/notes/20261104-repin-v043.md).

> **`v0.4.1 → v0.4.2` (2026-11-04): 498 commits, step three.** `core_overlay/`
> gained 13 unconditional Ruby 4.1 files, and the effects `string` mutators went
> 35 → 42 (bit ops). **`vendored_gem_sigs/prime/` is not vendored**: upstream
> loads it only on `require "prime"`, so the port mirrors that as a
> require-gated decline (see `PROVENANCE.md`). The raw sweep was **9,334 FPs**,
> all `call.unresolved-toplevel`, from two changes. Upstream stopped flagging
> `main`'s private methods (`include`, `private`, …) (#1683). A top-level
> `include` of an unresolvable module also silences every bare top-level call
> project-wide (#1706). **When MATCHED collapses (concurrent-ruby 5,699 → 10),
> check that every lost row is a reference retraction before trusting a
> 0-FP sweep.** See the [note](docs/notes/20261104-repin-v042.md).

> **`v0.4.0 → v0.4.1` (2026-11-04): 439 commits, step two of the walk to
> `v0.4.7`.** No vendored surface moved. The raw bump measured 0 fixture FPs
> and **35 sweep FPs**, all `def.override-visibility-reduced`, and each one is
> a row v0.4.0 had matched. Upstream now declines override lints and own-`def`
> typing wherever Ruby's ancestor order is not provable (#1578, #1594, #1606,
> #1623, #1631). Rake's `Task.prepend Module.new {…}` was enough to trigger
> it. The port now has a per-file ancestry census (`ancestry_facts.rs`) and a
> Ruby-order chain (`resolution_chain.rs`). See the
> [note](docs/notes/20261104-repin-v041.md).

> **`e59b7b89 → v0.4.0` (2026-11-04): 289 commits, step one of a tag-by-tag
> walk to `v0.4.7`.** rbs stays 4.2.0. The only re-sync that moved is
> `core_overlay/process.rbs` (`Process.last_status`, #1438). The plugin sig,
> `vendored_gem_sigs/`, effects and `capability_roles/` are byte-identical. The
> raw bump measured 1 fixture FP + 2 sweep FPs in two upstream commits:
> `900bc64c` (#1359, `while`/`until` entry and exit edges) and `1be2fd0b`
> (#1453, guards narrow constant receivers; `respond_to?` reads `Dynamic` on
> its truthy edge). A **`git bisect` attributed one sweep FP to `c1f96e24`**;
> re-running each side showed `1be2fd0b`. Re-run a bisect's verdict before
> believing it. The fragment probe found six gate-invisible FPs, filed as
> #446–#451. See the [note](docs/notes/20261104-repin-v040.md).

> **`v0.3.9 → e59b7b89` (2026-09-25): 1,030 commits, the first non-tag pin since
> the `v0.3.0` RC.** rbs stays 4.2.0. Three re-sync halves moved:
> - `core_overlay/` gained three files. `hash_rbs3.rbs` is **excluded**: the
>   reference gates it to rbs `< 4.0`.
> - The plugin sig went 1,840 → 2,006 lines, with 23 live FPs on a plugin project.
> - The effects mutator sets went hash 15 → **20** and string 26 → 35, and the
>   string set moved to `inference/string_mutation.rb`.
>
> **`rsync -a` keeps old mtimes, so cargo does not re-embed a re-synced overlay;
> `touch` it.** The raw bump measured 8 fixture FPs + 9 sweep FPs in two
> families: `5496acd6` (#1021 `imprecise_arg?`) and `ee33407e` (#1135, eval-block
> carve-out). The carve-out's companion `fb781023` is NOT ported (#141) and
> accounts for 3,002 of the 3,829 sweep gaps. The fragment probe found **ten
> retractions no gate can see**, filed as #133–#138. See the
> [note](docs/notes/20260925-repin-e59b7b89.md).

> **`v0.3.8 → v0.3.9` (2026-09-21): 447 commits, the largest `Fixed` list
> upstream has shipped — and the gentlest bump since `v0.3.1`.** rbs does NOT
> move (still 4.2.0, `vendor_rbs.py --check` exact on all 174 `.rbs`), the
> `data/` overlay does not move (`diff -r` clean both ways), and the effects
> catalogue is byte-identical on all three files. The ONE re-sync half that
> moved is the vendored plugin sig (1,735 → **1,840** lines, #916's
> `ActiveSupport::TimeWithZone < Time`), and fixture 98 gained rows for that
> surface because nothing else in this project can see it. Both standing
> exception tables stay EMPTY and the divergence registry stays empty. The raw
> bump measured **3 fixture FPs + 1 sweep FP**, three families: `6cde8381`
> (#657, `declines_bot?` reaches the shaped carriers), `152f7c9f` (#883, a
> rooted `::RUBY_VERSION` folds like its bare twin), and `1ad7351e` (#580,
> `MutationRejoin` grows an already-widened collection's value side — the
> sweep-only one). **The `v0.3.8` sweep budget is GONE**: #874 fixed the
> mutual-recursion re-walk, so `--sweep` runs end to end in under three minutes
> (the `mail` corpus 2,162 s → 37 s) and the "budget ~80 minutes" advice in step
> 7 no longer applies. New surface to keep an eye on:
> `data/capability_roles/capability_roles.rbs` (#976) is loaded into every
> default run; it was NOT vendored at this pin because rigor-rs then had no
> `conforms-to` support (superseded by issue #129 / ADR-0044, which vendors it
> — see step 3). See the
> [note](docs/notes/20260921-repin-v039.md).

> **`v0.3.4 → v0.3.8` (2026-09-09): four releases, 924 commits, and every one of
> the three re-sync halves moved.** rbs 4.1.1 → **4.2.0** (`vendor_rbs.py`
> rewrote 5 files / 15 lines — `IO#putc` / `StringIO#putc` overloads, concrete
> `ERB` / `Monitor` returns; `sig/shims/` and the `data/` overlay byte-identical);
> the vendored **plugin sig doubled** (867 → 1,735 lines, `v0.3.7`'s ActiveSupport
> `Time` / `Date` / `Duration` surface); the **effects catalogue** grew (registry 36 →
> 40 labels + a `descriptions:` block the port's reader had to learn; `core.yml`
> 80/420 → 82/424 with `Socket`'s identity rows demoted `io.net` → `io`); and the
> reference's `.rigor-effects.yml` moved to **schema 2** (`unresolved:` is a count,
> an empty `reach:` carries a note), which `harness/effects_diff.py` had to follow
> before its own self-test could pass. `UNBUILDABLE_DEFINITIONS` stays EMPTY; the
> divergence registry is EMPTY again (#437's fix `44bd23bf` is an ancestor —
> fixture 98's two rows now MATCH). The fixture-harness snapshot diff showed 2
> new reference diagnostics and **7 retractions**, bisected to four upstream
> commits (#537 untyped-argument overload pinning ×3, #533 unorderable `is_a?`
> guard, #739 mixin-module receiver, #619 constant-write meta-new body) and
> ported as four fixes — see the port spec
> [note](docs/notes/20260909-repin-v038-port-spec.md) and the bump note.
> Sweep numbers are in `harness/CORPUS.md`.

> `v0.3.4` **does not move rbs** (still 4.1.1, `vendor_rbs.py --check` exact on
> all 174 `.rbs`) and **does not move the `data/` overlay** (`diff -r` clean in
> both directions; the only "Only in reference" lines are the two deliberate
> omissions, `README.md` and `prism/`). Both standing exception tables stay
> EMPTY. So for the first time since the ritual was written, steps 3's two
> re-sync halves are both no-ops — and the bump is still **not** free: the
> `v0.3.2 → v0.3.4` step (151 commits, two releases) opened **48 false
> positives**, all one root cause, which the fixture harness could not see and
> only the sweep caught. See [note](docs/notes/20260823-repin-v034.md).
>
> Most of the 151 commits are the two new OPT-IN subsystems — the effect system
> (`rigor effects`, ADR-103) and `rigor unused` (ADR-102) — which are new
> commands, not new `check` behaviour, and are out of the port's parity scope
> ([ADR-0002](docs/adr/0002-diagnostic-set-parity.md) is about `rigor check`'s
> diagnostic set). The `check`-visible delta is ten engine commits, and their
> net on the FIXTURE corpus was **one** new reference diagnostic.

> Before that the pin HELD at `v0.3.4` from 2026-08-25 (master then 64 commits
> ahead, surveyed at 0 diagnostics added / 0 dropped on 9204 files; rbs 4.1.1 →
> 4.1.3 a library-code release with zero differing signature files —
> [survey](docs/notes/20260825-upstream-survey-v034-master.md)). The two weeks
> after that survey are where `v0.3.7`'s engine work landed, and the fixture
> harness alone caught seven retractions from it — the 9204-file sweep is what
> sizes the rest.

> Previous pin `v0.3.2` followed **rbs 4.1.1**, and the vendored RBS moved with
> it **in the same commit** (see the independent-pin note below — the two must
> match) — though only its version string: `vendor_rbs.py --check` against the
> 4.1.1 gem reports an exact match on all 174 `.rbs`, so `core/` + `stdlib/` are
> byte-identical to 4.1.0 and no signature resolution shifts. The `v0.3.1 →
> v0.3.2` bump (2026-08-09) measured **0 FP / 9204 files, gaps 1125 → 841**;
> the −284 is upstream retracting its own possible-nil FPs (#297), not port
> work. It also emptied BOTH standing exception tables:
> `UNBUILDABLE_DEFINITIONS` 12 → 0 (#299/#300/#301 fixed every collision it
> mirrored) and the divergence registry 1 → 0 (#237's fix is an ancestor).
> [note](docs/notes/20260809-repin-v032.md).

> **The `data/` overlay is the half that actually moves on a pin bump**, and
> `vendor_rbs.py` does not touch it. `v0.3.1 → v0.3.2` left the rbs tree
> identical while rewriting five overlay files and adding two directories, one
> of them load-bearing (`vendored_gem_sigs/racc/`, without which
> `Nokogiri::CSS::Parser`'s declared superclass does not resolve). Re-sync it by
> `diff -r`, not by copying the files a survey happened to name; `PROVENANCE.md`
> carries the executable recipe. The sharp edge: #300/#301 make the reference's
> `vendored_gem_sigs/{bundler,rubygems}/` DEPEND on the `rbs` gem's
> `sig/shims/`, which the reference loads on every run and rigor-rs does not
> vendor — syncing only `data/` left two live false positives
> (`Bundler.definition`, `Bundler.default_lockfile`) that the **9204-file sweep
> does not reach**. `overlay/rbs_shims/` closes them; a green sweep was not
> evidence there.

> The `v0.3.0 → v0.3.1` bump (41 commits, 2026-07-31) contributed **zero**
> upstream logic delta on 7131 corpus files; everything measurable came from the
> rbs version (4.0.3 → 4.1.0), and it closed 2 more gaps than it opened. Two
> port-side fixes were needed for 4.1.0's rewritten core signatures: bounded
> method type parameters (`[I < _ToInt] (I index)`) now resolve to their bound,
> and `-> instance` on an instance method resolves to the receiver's class.
> [note](docs/notes/20260731-upstream-pin-v031-rbs41.md). The pin then HELD at
> `v0.3.1` from 2026-08-07 to 2026-08-09 waiting for a tag, over a surveyed +150
> commits worth **2 diagnostics on 9204 files** — rigor-rs was silent at both,
> including the `c7f28da1`/#271 add, which was a new upstream FP. **That caveat
> is now moot: #298 fixed #271 before `v0.3.2`.**
> [survey](docs/notes/20260807-upstream-survey-v031-to-master.md).

> Previous pin: `v0.3.1` (`c39e6675`). Before it, `v0.3.0` (`5802c990`), and
> before that `7a69f142` (the v0.3.0 RC);
> that 42-commit bump was behaviour-neutral in every shipped profile, its only
> delta being 4 reference-only diagnostics traced by bisect to `861b08b9`
> (ADR-93 auto-wire of `rigor-rbs-inline` — inline `#:` annotations are now read
> by default, so the port's inline-RBS deferral
> [ADR-0035](docs/adr/0035-inline-rbs-deferred.md) becomes measurable as
> coverage gaps). Upstream's own inference additions stay off by default:
> `parameter_inference:` (ADR-67 WD6) is opt-in — upstream **declined** to flip
> it (#205) — and `static.value-use.void` is bleeding-edge.
> [note](docs/notes/20260731-upstream-bump-7a69f142-v030.md).

> **The local Ruby must resolve the rbs the pin bundles** (`rbs 4.2.0` today), and
> since `v0.3.8` its VERSION is load-bearing too: ADR-47 WD5's version guards fold
> against the analyzer's OWN runtime (upstream #871), while rigor-rs bakes
> `HOST_RUBY_VERSION` / `HOST_RUBY_ENGINE`. A host Ruby that moves under the harness
> therefore flips the oracle's verdict on a guard while the port keeps folding the
> baked one — measured 2026-09-09 on `RUBY_VERSION == "4.0.5"`: `:truthy` under ruby
> 4.0.5, `:falsey` under 4.0.6, i.e. an unregistered false positive from a patch bump
> alone. Fixture 103 is written to be verdict-STABLE across host Rubies (every
> comparison is against a version far from any Ruby this toolchain runs on, and its
> one live equality tests `RUBY_ENGINE`); keep any new version-guard row that way, or
> pin the row with `RIGOR_RUBY_VERSION`.
> The harness invokes the reference with a plain `ruby -I`, so RubyGems serves
> the highest installed version; running the oracle against a different rbs than
> upstream ships silently compares against different core signatures. `gem list
> rbs` should show 4.2.0 as the newest.

The differential harness (`harness/run.rb`, `harness/snapshot.rb`) defaults
`REFERENCE_RIGOR_DIR` to this submodule (`harness/lib.rb`). The reference-free
snapshot gate (`harness/run_snapshot.rb`, the CI `parity` job) never touches it —
it replays the pinned snapshots under `harness/snapshots/`, which were generated
from this exact reference version.

Note: the vendored RBS (`crates/rigor-index/vendor/rbs`, **rbs-4.2.0**) is a
**separate pin** with its own `PROVENANCE.md` — but it is not independent in
practice: it must carry the same rbs version the reference bundles, or the two
sides read different core signatures. Upstream bundled rbs-4.0.3 from `v0.2.7`
through `v0.3.0`, moved to 4.1.0 in `v0.3.1`, to 4.1.1 in `v0.3.2` and to 4.2.0
in `v0.3.7`, so the
vendored tree moved with it (the 4.1.1 step changed the version string only —
`core/` + `stdlib/` are byte-identical to 4.1.0).
`harness/vendor_rbs.py --check` verifies the tree still matches its source gem
exactly. It does NOT verify `overlay/`, which tracks the reference pin instead —
see step 3 below.

## First-time setup

```sh
git submodule update --init reference/rigor
# The reference is plain Ruby run in place — no build step:
mise exec ruby@4.0.5 -- ruby -I reference/rigor/lib reference/rigor/exe/rigor --version   # -> rigor 0.5.1
```

## Oracle invocation hazard: stale-gem plugin hijack (issue rigortype/rigor#194)

Since the ADR-93 auto-wire (upstream `861b08b9`), the reference `require`s
`rigor-rbs-inline` at startup. A bare `ruby -I reference/rigor/lib` invocation
lets RubyGems resolve that require against an INSTALLED `rigortype` gem's
bundled plugin copy — a stale version without the annotation gate synthesizes
untyped skeletons for every source file and silently poisons every diagnostic
comparison (measured: three phantom "regressions", one phantom feature). Every
oracle invocation MUST therefore pin the checkout's own plugin:

```sh
ruby -I reference/rigor/lib -I reference/rigor/plugins/rigor-rbs-inline/lib \
  reference/rigor/exe/rigor check <path>
```

`harness/lib.rb`, `harness/fp_audit.py` and `harness/probe.py` do this
unconditionally. Ad-hoc probes must too.

**Status (verified at the `v0.3.4` pin on 2026-08-26; the mechanism is unchanged
at `v0.3.9`, where the same defensive `-I` is still passed):** upstream
fixed the MECHANISM — `Loader.bundled_plugin_path` (ADR-93 WD5, "#194 slice
2") requires bundled plugins by an engine-anchored absolute path, and that
was live-verified on a machine carrying a genuinely stale `rigortype 0.2.4`
gem: `rigor plugins` resolved to the pinned checkout with no defensive
`-I`. So the flag is now **defence in depth, not load-bearing** — but keep
passing it: it costs nothing, and it becomes load-bearing again the moment
anything runs an oracle at a pin older than the fix.
[batch 3](docs/notes/20260826-upstream-feedback-batch3.md).

## Oracle invocation hazard 2: cross-checkout result-cache hits

The reference's persistent result cache (`.rigor/cache`, on by default,
stat-mode validation, keyed by cwd) is NOT scoped to the reference version
that produced it. Two invocations sharing a cwd — e.g. a pin-vs-tip self-diff —
silently cross-serve each other's cached diagnostics, making a "0/0" diff
meaningless (measured 2026-07-19: pin 0.3 s vs tip 26.8 s on gitlab-foss lib
was the tell; symmetric 24 s/24 s once eliminated). Any comparison of two
reference checkouts MUST pass `--no-cache` and run each invocation from its
own fresh temp cwd.

Harness status (audited 2026-07-19): `harness/lib.rb` (`run_reference`, used by
run.rb/snapshot.rb) uses a fresh per-invocation `Dir.mktmpdir` cwd — safe.
`harness/fp_audit.py` previously ran from a shared persistent `cwd="/tmp"`
(a stale `/tmp/.rigor/cache` could survive a pin bump and poison a
re-baseline); it now uses a fresh temp cwd AND `--no-cache`.

## Oracle invocation hazard 3: `REFERENCE_RIGOR_DIR` pointed off the pin

`harness/lib.rb` lets `REFERENCE_RIGOR_DIR` override the oracle. Pointing it at
a *working* rigor checkout (e.g. `/Users/megurine/repo/ruby/rigor`) silently
compares against a DIFFERENT version: measured 2026-07-25 that tree was
`2fd08368`, **56 commits ahead of the pin**, and `harness/run.rb` reported
**213 unregistered FPs** where the pinned submodule reports **0**. The oracle
is the PIN, not any local checkout. If a linked git worktree has an unpopulated
submodule, run `git submodule update --init reference/rigor` there — never
redirect the variable to another tree. (Failure is loud, not silent: it shows
up as a red gate, so no past green result is suspect — but it can send you
chasing a non-bug.)

## Oracle invocation hazard 4: the v0.5.x `.tool-versions` (Ruby 4.0.10) and the inline-RBS host dependency

The `v0.5.x` submodule carries `.tool-versions` / `.ruby-version` = `4.0.10`
(upstream #3694), while the host oracle is Ruby `4.0.5` with `rbs 4.2.0`,
`prism 1.9.0`, `language_server-protocol 3.17.0.6`, `bigdecimal 4.1.3`. On
this host a bare `ruby` run with cwd inside a `v0.5.x` tree or archive made
mise download and install Ruby 4.0.10 and re-point `ruby@4`, `ruby@4.0` and
`ruby@latest` at it; that Ruby has none of the oracle's host gems. Run the
oracle only with an explicit Ruby 4.0.5
(`mise exec ruby@4.0.5 -- ruby …` or the absolute path
`/Users/megurine/.local/share/mise/installs/ruby/4.0.5/bin/ruby`) from a cwd
**outside** `reference/rigor` and any export; verify `ruby -v` afterwards.
Also record: at `v0.4.9` the oracle's answer on inline annotations depended on
whether the host had the `rbs-inline` gem (this host did not, so `v0.4.9` read
none); from `v0.5.0` the built-in `rbs` ≥ 4.1 parser makes the inline reader
default-on regardless of the host gem (`InlineRbsReader.reader_available?`).

**Decision (pin `v0.5.1`, 2027-01-01):** keep the oracle at Ruby **4.0.5** for
this pin. Moving to 4.0.10 is a separate host/toolchain change: it would
require installing the oracle's gems into 4.0.10, re-deriving
`conformance_load_set`/`unbuildable_classes` against that gem set, and
re-checking the version-guard fixtures (the port bakes
`HOST_RUBY_VERSION = "4.0.5"`, `crates/rigor-infer/src/version_guard.rs:101`,
and fixture 103's live equality tests `RUBY_ENGINE`). Upstream judged ADR-139's
edge matrix on Ruby **4.0.10**, so the CRuby tables of N5 and N6 name the Ruby
they were generated with. Every harness script runs from the repo root
(outside the submodule) as `mise exec ruby@4.0.5 -- ruby …` or
`mise exec ruby@4.0.5 -- python3 …`; never run bare `ruby` with cwd inside
`reference/rigor`.

## Bumping the pin (following upstream)

> **Step 0 — read the release's `Fixed` section as an FP LIST, and diff it
> against our own open upstream issues.** Every "no longer reports X" bullet is
> a place the port may now be strictly LOUDER than the oracle, with no code
> change on our side: upstream retracted a diagnostic, we did not. A retraction
> is invisible to step 5's snapshot diff — rigor-rs never emitted it on a
> fixture either — so only step 7's sweep can see it, and only if a corpus file
> happens to exercise the shape. This is not hypothetical: the `v0.3.2 →
> v0.3.4` bump landed ALL FIVE defect reports of our own feedback batch 3 at
> once and opened **50 false positives**, three of the five being reference FPs
> this project had adjudicated and deliberately left matched. **A filed upstream
> issue is a scheduled port obligation**, and the bump that lands the fix is
> when it comes due. Expect step 7 to send you back to step 4.
> Upstream keeps fixes as `changelog.d/fixed/` fragments. Probe each one
> against the old pin, the new pin and the port: that is the only instrument
> that sees a retraction no fixture or corpus file exercises.
> [note](docs/notes/20260823-repin-v034.md).

1. Fetch + check out the new tag inside the submodule:
   ```sh
   cd reference/rigor && git fetch --tags && git checkout vX.Y.Z && cd -
   ```
2. Record the new gitlink in the superproject: `git add reference/rigor`.
3. **Check whether the release moved rbs** (`git -C reference/rigor show
   vX.Y.Z:Gemfile.lock | grep '^    rbs ('`). If it did, install that rbs so the
   local `ruby` resolves it, and re-vendor in the SAME commit:
   ```sh
   gem install rbs -v <version>
   python3 harness/vendor_rbs.py "$(gem env gemdir)/gems/rbs-<version>"
   ```
   **The port's RBS *parser* is a separate surface and does not move with
   this.** It is `vendor/ruby-rbs-sys/` (issue #169): crates.io
   `ruby-rbs-sys` 0.3.0, i.e. the rbs **4.0.2** C parser, with only
   ruby/rbs#3082 (non-ASCII identifiers) backported. A pin that moves rbs
   past another parser change leaves the port's grammar behind the oracle's.
   Read the rbs release's parser changes as a list of files the reference now
   parses differently. Then check crates.io: once an official `ruby-rbs-sys`
   built on rbs ≥ 4.2 exists, the exit condition in that tree's `VENDORED.md`
   has been met.
   Also re-sync `vendor/rbs/overlay/` from the reference's own `data/`
   (`data/core_overlay/`, `data/vendored_gem_sigs/` — see `PROVENANCE.md` for the
   `rsync` recipe; those track the reference PIN, not the rbs version, and
   `vendor_rbs.py` never touches them). **Drive this off `diff -r`, both
   directions, not off a list of files a survey named** — the `v0.3.1 → v0.3.2`
   bump moved five files and added two directories where the survey had named
   one, and one of the additions (`vendored_gem_sigs/racc/`) was load-bearing.
   Read every "Only in reference" line as a new file to consider, and re-check
   whether the reference's `data/` has started DEPENDING on a signature source
   rigor-rs does not vendor: `v0.3.2` made `bundler`/`rubygems` defer to the
   `rbs` gem's `sig/shims/`, which cost two false positives until
   `overlay/rbs_shims/` was added — and the sweep could not see either, because
   no corpus file called the methods. A hand probe of the moved surface against
   the oracle is part of this step, not optional.

   **Re-sync `crates/rigor-index/vendor/plugins/` too** — it is a third
   pin-tracking surface, and until 2026-08-25 this ritual did not mention it. The
   `activesupport-core-ext` copy was taken in 2026-06-26 from a LOCAL rigor
   checkout (hazard 3, applied to a file instead of an env var) and never moved
   again; by the `v0.3.4` pin the drift was **10 live false positives**. Copy the
   PINNED submodule's plugin `sig/` byte-for-byte and `shasum` both sides — see
   `crates/rigor-index/vendor/plugins/PROVENANCE.md`, which also records why
   upstream's `data/gem_overlay/` twin is the wrong file to copy. **Neither sweep
   tool can see this surface**: `fp_audit.py` and `gap_census.py` run both sides
   from a clean cwd, so no `.rigor.yml` is read and no plugin is ever loaded.
   Harness fixture 98 is the only gate on it.

   **Re-sync `crates/rigor-effects/vendor/effects/` too** — the THIRD
   pin-tracking tree this step re-syncs (after `vendor/rbs/overlay/` and
   `vendor/plugins/`), added 2026-08-26 with the effect catalogue
   ([ADR-0043](docs/adr/0043-effect-system-port-parity-model.md) slice 1):
   ```sh
   python3 harness/vendor_effects.py --check   # exit 1 on ANY byte difference
   python3 harness/vendor_effects.py           # re-vendor from the pinned submodule
   ```
   On a mismatch, re-vendor and **read the diff as a semantic change, not a
   copy** — step 3's standing advice applies verbatim here, because a catalogue
   re-audit that moves `IO#write` from `io` to `io.fs.write` changes every
   summary with no source change on either side. `retired:` gaining an entry and
   a `vocabulary:` bump are the two that can invalidate a committed
   `.rigor-effects.yml`; a `schema:` bump changes the row grammar. **The
   behavioural instrument cannot cover this**: `harness/effects_diff.py` grades
   **6 of the catalogue's 420 rows (1.4 %)**, so a drift in the other 414 is
   invisible to it — exactly the shape that made harness fixture 98 insufficient
   for the plugin RBS. `crates/rigor-effects/tests/upstream_data_specs.rs` (the
   ported upstream data specs) and the embedded-bytes digest assertion are the
   other two layers; see that tree's `PROVENANCE.md`.

   **Re-sync `crates/rigor-index/vendor/capability_roles/` too** — the reference's
   `data/capability_roles/` (`v0.3.9`'s #976: `_Closable`, `_RewindableStream`,
   `_ClosableStream`, `_FileDescriptorBacked`, `_Callable`), vendored since the
   port reads `%a{rigor:v1:conforms-to …}` (issue #129,
   [ADR-0044](docs/adr/0044-conforms-to-directive.md)). Until then it was
   deliberately NOT vendored because the directive was never read; that premise
   is gone. A role there RESOLVES a directive that would otherwise be an
   unresolved-interface row, and its members are what the presence check
   requires, so a drift changes rows with no source change on either side:
   ```sh
   diff -r -x PROVENANCE.md reference/rigor/data/capability_roles crates/rigor-index/vendor/capability_roles
   ```
   On a difference, copy, `touch crates/rigor-index/src/rbs/conformance.rs` (the
   file is `include_str!`-embedded) and update the sha256 in that tree's
   `PROVENANCE.md`; `vendored_catalogue_matches_the_pin` fails until you do. A NEW
   file there is a new decision, not a copy. **Neither sweep tool can see this
   surface** (both run configless, and the scan needs a configured
   `signature_paths:`): harness fixture 115 is the gate. The scan also trusts
   the port's bundled surfaces only where they match the reference's default
   environment; re-derive the names where they do not (ADR-0044, host-gem
   dependent exactly like the table below):
   ```sh
   ruby harness/conformance_load_set.rb --check                                  # else: --write
   ruby harness/conformance_load_set.rb --check --plugin activesupport-core-ext  # must add nothing
   ```

   Then re-derive the classes whose DEFINITION the reference cannot build —
   `DEFAULT_LIBRARIES`, the vendored gem sigs and the host's own gem `sig/`
   directories collide, and a collision blinds the oracle on that whole class:
   ```sh
   ruby harness/unbuildable_classes.rb --check   # else: paste the printed table
   ```
   And re-run `python3 harness/effects_diff.py --self-test` before anything
   else on the effects side: the grader mirrors the reference's snapshot
   serialiser byte for byte (`PORT_SNAPSHOT_SCHEMA`, the empty-`reach:` note),
   so a serialiser change upstream fails the self-test on EVERY corpus, which is
   the intended tell — `v0.3.6`'s schema 2 did exactly that at the `v0.3.8` bump.
   A `MISSING` line is a false positive rigor-rs will now emit; a `STALE` line
   means the collision is gone and rigor-rs should resume witnessing. Both need
   the `UNBUILDABLE_DEFINITIONS` table in `crates/rigor-index/src/rbs.rs` updated
   in the same commit.

   **Run this in the project's normal dev environment — the same one the gates
   run in.** Unlike everything else in this ritual, the answer is NOT a pure
   function of the pin: `RBS::EnvironmentLoader` prefers an installed gem's own
   `sig/` over `rbs`'s `stdlib/` copy, so *which* signatures collide depends on
   the host's gem set. Measured on the `v0.3.1` pin: with the `bigdecimal` gem
   absent, the same pinned reference builds `BigMath` and the set shrinks from 12
   to 11. (At `v0.3.2` the table is EMPTY — record `gem list bigdecimal` when it
   next changes, so a future reader can tell a pin fix from a gem removal.) So **a
   diff here can mean a GEM changed rather than upstream changing** — the script
   tags each colliding source `[env]` (host-installed gem) or `[pin]` (the
   reference's own `data/` tree, or the version-locked rbs gem); check those tags
   before concluding anything about upstream
   ([note](docs/notes/20260731-bigmath-ingestion-asymmetry.md)).
4. **Re-baseline the harness** against the new reference:
   ```sh
   ruby harness/snapshot.rb        # regenerate harness/snapshots/*.json
   ruby harness/run.rb             # live differential — must PASS, 0 FP
   ruby harness/run_snapshot.rb    # reference-free gate — must PASS
   ```
5. Review the snapshot diff: any newly-appearing reference diagnostics are
   candidate coverage to port (new rules / behaviours in `vX.Y.Z`); any that
   rigor-rs now emits but the reference dropped is a regression to fix or a
   divergence to register ([ADR-0011](docs/adr/0011-reference-oracle-exceptions.md)).
   Also walk `harness/divergence-registry.yml`: an entry whose upstream fix is now
   an ancestor MUST be removed (`git -C reference/rigor merge-base --is-ancestor
   <fix> HEAD`). Remove the ENTRY, not the fixture — once both sides agree the
   fixture becomes positive parity coverage, and fixture 79 is one of the few that
   exercises project-`sig/` behaviour, which neither sweep tool can see.
6. **Re-measure the ported reference-implementation constants** — they can move
   silently across releases. Currently: the shape-tier thresholds
   ([ADR-0039](docs/adr/0039-shape-typing-tier.md)) — `ARRAY_NEW_TUPLE_LIMIT`
   (grep `method_dispatcher.rb`, empirically probe `Array.new(n)`-slice
   possible-nil around the boundary) and, once ported, the other
   `constant_folding.rb` / `shape_dispatch.rb` limits. The bundled-name tables
   are another such surface: `BUNDLED_PLUGIN_NAMES` / `BUNDLED_SKILL_NAMES`
   in `crates/rigor-cli/src/main.rs` (the `Unknown plugin:`/`Unknown skill:`
   error surface) and `BUNDLED_PLUGIN_GEMS` in `config.rs` all transcribe
   directories of the reference's `plugins/` + `examples/` + `skills/` trees,
   and a bump that adds or removes a bundled directory desyncs them silently
   (v0.4.8 added `rigor-rbs-contract`; #376). Re-derive them here with
   `cargo test -p rigor-cli bundled_` —
   `bundled_name_tables_match_the_pinned_reference` and
   `bundled_plugin_gems_match_the_pin` rebuild each table from the populated
   submodule the way the upstream `discover` methods do and fail on any
   drift. Both tests skip where the submodule is unpopulated (CI's
   `build + test` job checks out without submodules, and `gate.sh` tests only
   crates the branch touched), which is why THIS step, not a gate, is the
   tie.
7. **Re-run the corpus gates on the RELEASE binary** — `cargo build --offline
   --release -p rigor-cli`, then `python3 harness/fp_audit.py --gaps --sweep`
   (must be 0 FP) and `python3 harness/gap_census.py --sweep` for the new gap
   baseline. Record both in `harness/CORPUS.md`. **Each takes about three
   minutes at `v0.3.9`** — the `v0.3.7` performance regression that made this
   an 80-minute gate (rufo's `formatter.rb`, upstream #547) was fixed by #874,
   and that corpus's reference arm went 2,162 s → 37 s. Expect the sweep to
   find families the fixture corpus cannot: at `v0.3.8` it found two (#627
   version guards, #540 mutated constants) on top of the four the snapshot diff
   showed, and at `v0.3.9` it found the bump's third and largest family (#580
   `MutationRejoin`) where the fixtures found two.
   **Compare the per-corpus MATCHED counts, not just the FP count**: a fix that
   over-declines passes the 0-FP gate while silently costing matched rows, and
   at `v0.3.9` the first cut of the #580 port did exactly that (mastodon 420 →
   419, recovered by modelling the union re-join rather than collapsing to
   untyped). When the raw FP count is huge, count it by (corpus, rule) before
   reading rows: a six-figure count has been one rule on two corpora. Also
   `python3 harness/effects_diff.py`: the
   effects gate has its own retraction class (`v0.3.5` made `super` taint).
8. Update the tag/commit in this file (and `PROVENANCE.md` if rbs moved), record
   the numbers in `harness/CORPUS.md` and on the PR, write a dated note in
   `docs/notes/`, and update the pin line in `docs/CURRENT_WORK.md` — the
   note and PR carry the record; no ledger entry.
