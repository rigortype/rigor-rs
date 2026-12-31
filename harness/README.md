# Differential Parity Harness

This directory implements the differential parity harness for rigor-rs, per
ADR-0002 (diagnostic-set parity via snapshots) and ADR-0011 (divergence
registry).

## Two ways to run the gate

| Script                   | Reference needed? | Role                                              |
|--------------------------|-------------------|---------------------------------------------------|
| `harness/run.rb`         | **Yes** (live)    | **Local source-of-truth gate**; regenerates snapshots |
| `harness/run_snapshot.rb`| **No**            | **CI parity gate** — compares against committed snapshots |

Both apply the IDENTICAL gate semantics (shared in `harness/lib.rb`): a
`(rule, line, column)` match over error/warning severities, false positives
fail, missing diagnostics are coverage gaps, and the divergence registry
excuses specific extras. `run_snapshot.rb` differs only in WHERE the expected
reference diagnostics come from (a committed JSON snapshot vs. a live reference
run) — it never touches `REFERENCE_RIGOR_DIR`. The fixture gate stays
error/warning; the [all-severity probes](#all-severity-probes) below are the
every-severity parity surface.

### Ruby: the harness needs the reference's version

`harness/lib.rb` uses endless method definitions, so every harness script
(`run.rb`, `run_snapshot.rb`, `snapshot.rb`) and `fp_audit.py`'s reference
side need the same Ruby the reference pins (`UPSTREAM.md`: ruby >= 4.0). The
macOS system `/usr/bin/ruby` is 2.6 and dies with a confusing
`syntax error, unexpected '='` in `lib.rb` — run the gate through a version
manager instead, e.g. `mise exec ruby@4.0.5 -- ruby harness/run_snapshot.rb`
(puts that Ruby's `bin` on `PATH` for `fp_audit.py` too).

### Live gate (local, needs the reference)

From the repo root:

```
ruby harness/run.rb
```

The script will:
1. Build `target/debug/rigor` if the binary is absent (`cargo build --offline -p rigor-cli`).
2. Run both the reference Ruby Rigor and rigor-rs over every `harness/corpus/*.rb` fixture.
3. Print a per-fixture report and a summary.
4. Exit `0` if no unregistered false positives are found; exit `1` otherwise.

### Snapshot gate (CI, no reference)

```
ruby harness/run_snapshot.rb
```

Identical to `run.rb` but loads each fixture's pinned reference diagnostics
from `harness/snapshots/NN_name.json` instead of running the live reference. It
needs only the built `rigor` binary + Ruby + the committed snapshots — no
reference checkout. This is the gate the `parity` job in `.github/workflows/ci.yml`
runs on every PR.

## Reference snapshots

`harness/snapshots/NN_name.json` pins the reference's expected diagnostic set
for each fixture: a stable, sorted, pretty-printed list of
`{rule, line, column, severity, message}` (the gate keys on
`(rule, line, column)`; `severity`/`message` are for human review). The
absolute `path` is deliberately omitted — it is machine-specific and the
generator already filters to the fixture.

### Regenerating snapshots (needs the reference)

Regenerate whenever a fixture changes or the pinned reference updates, then
commit the diff:

```
ruby harness/snapshot.rb           # rewrite every snapshot from the live reference
ruby harness/snapshot.rb --check   # verify snapshots are up to date (exit 1 on drift)
```

Output is deterministic (sorted, pretty, trailing newline), so a no-op
regeneration produces no diff. The live `harness/run.rb` remains the
source-of-truth: the snapshots are derived from it, and snapshot-mode must
always agree with a live run (same matched / 0 FP / same missing set). Plugin
sidecar fixtures (`NN_name.rigor.yml`) are handled exactly as `run.rb` does
(the generator runs the live reference with the plugin `-I` + `--config`).

### Environment variables

| Variable             | Default                              | Description                        |
|----------------------|--------------------------------------|------------------------------------|
| `REFERENCE_RIGOR_DIR`| `reference/rigor` (the PINNED submodule) | Reference checkout. Never point this at a working checkout — `UPSTREAM.md` hazard 3 |
| `RIGOR_RS_BIN`       | `target/debug/rigor`                 | Path to the rigor-rs binary. Debug is right for this fixture loop; the corpus-scale tools deliberately measure `target/release/rigor` — see [CORPUS.md](CORPUS.md#which-binary-is-rigor-rs) |
| `CORPUS_DIR`         | `harness/corpus`                     | Directory of fixture `.rb` files   |
| `DIVERGENCE_REGISTRY`| `harness/divergence-registry.yml`    | Path to the divergence registry    |

## Parity discipline

The gate is: **rigor-rs must never emit a diagnostic the reference does not emit.**

| Category                    | Name in harness   | Effect on CI              |
|-----------------------------|-------------------|---------------------------|
| Both emit `(rule, line, col)` | **matched**       | Green — parity confirmed  |
| Reference emits, rigor-rs doesn't | **missing** (coverage gap) | Reported, not a failure — expected during the port |
| rigor-rs emits, reference doesn't, **registered** | **extra (registered)** | Green — excused divergence |
| rigor-rs emits, reference doesn't, **unregistered** | **extra (unregistered)** | **RED — hard failure** |

Coverage grows over time as rigor-rs implements more rules. The coverage
percentage is `matched / |reference diagnostics|`.

### Why this framing?

Rigor's defining property is zero false positives. An `extra` diagnostic
means rigor-rs is noisier than the reference — that is a regression the port
must never introduce. Missing diagnostics (coverage gaps) are expected and
harmless during the incremental port.

## Corpus

`harness/corpus/` contains small self-contained fixture files. Each file has
a header comment documenting the expected reference diagnostics and the
current rigor-rs support status. Fixtures are numbered:

- `01`-`06`: cases rigor-rs already handles (tracer-bullet `call.undefined-method`)
- `07`-`09`: coverage-gap cases (rules not yet implemented in rigor-rs) that
  exercise the `missing` path without causing failures

### Fixture conventions

- **Sidecar config** — `corpus/NN_name.rb` may ship `corpus/NN_name.rigor.yml`;
  both tools then run with `--config <sidecar>` (used for plugin fixtures, ADR-25).
- **Project sig/** (ADR-0033) — `corpus/NN_name.rb` may ship a sibling directory
  `corpus/NN_name.sig/` of `.rbs` files. The harness stages a copy as `sig/` in
  each tool's cwd, so the default `signature_paths: ["sig"]` ingests it — the two
  implementations run symmetrically over the real project-signature path (e.g.
  `37_project_sig_new`, `38_project_sig_negatives`).
- **Project fixture** (issue #129, ADR-0044) — a fixture shipping BOTH a sidecar
  and a `.sig/` dir stages the sidecar as the cwd's own `.rigor.yml` (no
  `--config`: the reference resolves a config file's relative
  `signature_paths:` against that file's directory). Rows positioned in the
  staged `sig/*.rbs` are compared too, keyed by their `sig/`-relative `file`
  (e.g. `115_conforms_to_directive`, whose rows sit at `.rbs` annotations).
- **rbs collection** (ADR-0034) — `corpus/NN_name.rb` may ship a sibling
  `corpus/NN_name.collection/` whose CONTENTS (an `rbs_collection.lock.yaml` +
  a `.gem_rbs_collection/` tree) are copied into each tool's cwd root, so the
  default `rbs_collection.auto_detect` discovers and ingests the gem RBS (e.g.
  `39_rbs_collection_new`).

A staged fixture (sig/ or collection) runs BOTH tools with `chdir` into the
staged tmpdir, so they see an identical project layout — no per-tool config
divergence.

## Cluster repro rows

`harness/clusters/<name>/` is the absorbed-issue corpus for a cluster epic:
`<N>.rb` is one repro row for issue `N`, `<N>-<k>.rb` numbers several, and
`manifest.json` carries the frozen issue list plus rows deliberately skipped
(with the reason) rather than measured on the wrong input. Run
`python3 harness/clusters/run.py <name>` (for the flow cluster,
`python3 harness/clusters/run.py flow`); it probes each row through
`harness/probe.py -f`, so the comparison is the full diagnostic tuple including
the message plus the exit code, then tables each issue as `all-match`,
`diverges`, `no-row` or `skipped`. `all-match` requires every row to be
measured and match; if some rows were skipped and none diverged, the issue
is `skipped`. `--json` emits the epic-comment form. The
runner exits non-zero only for a harness error — oracle divergence is the data
the cluster slices are meant to close. A row needing project layout records
`# probe-project: <dir>` in its header, which the runner passes to probe.py as
`--dir` instead of hand-rolling either engine. Rows are copied from the issue;
when the recorded tuple implies a receiver binding or metasyntactic literal the
issue itself omits, the row adds only that minimum and says so in its header,
otherwise the row is skipped rather than measuring the wrong input.

## Oracle-row corpus (imported)

`harness/clusters/oracle/` holds 485 parity rows generated from upstream's
CRuby-oracle matrices (`spec/fixtures/oracle_rows/*.yml`, H-F0 #3554). The five
input files are vendored verbatim under `oracle/yml/` from a `git archive`
export of upstream `v0.5.1` (`39fb67d80b97d044312c47961a9985a312dd8eba`); they do
not exist at the `v0.4.9` pin, which is unchanged. `slot_landing_sites.yml` is
vendored but not imported (`witness: kernel`, no programs; Phase 1.6 / I6).

`oracle/import.py` deterministically expands the yml into 168 per-cell
`edge/` files, 227 `mut/` files, 90 `run_point/` files, 5 `projects/<id>/` sig
projects and `manifest.json`. `import.py --check` regenerates into a temp dir
and requires byte-identity (the pin-bump gate); `--witness` runs each program
under Ruby 4.0.5 from a temp cwd and requires it to finish.

`oracle/run.py` probes each row through `harness/probe.py` and judges the
filtered tuples itself (never probe.py's exit code), filtering `dump.type`
tuples off the reference side and failing loudly if the port ever emits one.
Verdicts: `match`, `ref-only` (reference fires, port silent; FP-safe, **never
coverage** — I14), `future-fp` (`stale(#N)` rows where the port fires; parity
today, scheduled FP at the bump), `gap` (`control: must-report` rows where the
port is silent), `drift` (both fire, tuples differ), `fp` (port fires where the
pin reference is silent — exit 1, the hard bar), `harness-error` (exit 2). See
[clusters/oracle/README.md](clusters/oracle/README.md) for the layout, verdict
table and regeneration recipe.

## Divergence registry

`harness/divergence-registry.yml` lists excused `extra` entries per ADR-0011.
Each entry must:
- Identify `(fixture, rule, line, column)` precisely
- Explain `reason` why the reference is wrong
- Link an `upstream` issue/PR on `rigortype/rigor`

Entries are removed once the upstream fix lands and the pinned reference is
bumped. The registry is expected to trend toward empty as both implementations
converge.

## Real-corpus false-positive sweep

`harness/run.rb` gates on 76 hand-built fixtures; real code finds what fixtures
structurally cannot (an all-ASCII, well-formed corpus cannot contain an encoding
or scoping bug — [note](../docs/notes/20260731-survey-fp-triage-24.md)).
`fp_audit.py` sweeps real corpora from one membership list,
`harness/sweep-corpora.yml`:

```sh
python3 harness/fp_audit.py --gaps --sweep   # the standing set, per-rule gap map
```

A **CI subset** of the smaller public survey gems (mail, concurrent-ruby,
net-ssh, haml) is listed in `harness/sweep-corpora-ci.yml` and run by
`.github/workflows/fp-sweep-ci.yml` on pull requests and in the merge queue.
That job is advisory until promoted; it is not a substitute for the standing
set. Paths in the CI manifest are repo-relative (`ci-corpora/...`);
`fp_audit.py` resolves them against the repo root (or `SWEEP_CORPORA_ROOT`).

```sh
SWEEP_CORPORA=harness/sweep-corpora-ci.yml python3 harness/fp_audit.py --gaps --sweep
```

`--sweep` exists so the sweep set is a committed, reviewable thing instead of
whatever directories the last session typed. That drift is not hypothetical: the
survey corpora sat outside the hand-typed set and carried 24 false positives
nobody was measuring. A manifest entry that is absent on this machine is
reported as `SKIPPED` — a partial sweep must never read as a full
one.

It runs each side from a clean cwd (core+stdlib only), so **no project-`sig/`
behaviour is measured** — and no plugin, and no `.rigor.yml` at all.
That blind spot has now cost two separate live-FP findings: the `sig/shims`
dependency at the `v0.3.2` re-pin, and a stale vendored plugin RBS worth 10 false
positives at `v0.3.4` ([note](../docs/notes/20260825-upstream-survey-v034-master.md)).
Config-gated surfaces need a hand-built project, a sidecar-config fixture
(fixtures 17 and 98), or `effects_diff.py` below.

## Effect-summary differential (project-level)

```sh
python3 harness/effects_diff.py               # the standing set: fixtures + mastodon/app
python3 harness/effects_diff.py --scale       # …and the opt-in large corpora too
python3 harness/effects_diff.py --self-test   # grade the oracle against itself
python3 harness/effects_diff.py --list        # what would be measured, and what is absent
python3 harness/effects_diff.py <project-dir>  # any project with a .rigor.yml
```

Grades `rigor effects --full --format=json` per method, for the effect-system
port ([ADR-0043](../docs/adr/0043-effect-system-port-parity-model.md)). An effect
summary is not a diagnostic set — it is keyed by a method, not a location, and it
carries a proven lane, a declared lane and an exhaustiveness bit — so the verdict
is four-way rather than two: `MATCH`, `UNDER` (the port claims less: expected,
the arc's odometer), `OVER` (the port claims more: **the gate**, because the
proven lane is the only lane a verdict may read), and `DECLARED-MISMATCH`.

It is the first instrument here whose unit is a **project directory** and which
runs each arm *in* it, so it is also the first one that sees `.rigor.yml`,
project `sig/` and plugins. Fixture projects live in `effects-corpus/`.

### The standing set is fixtures **plus a real project**

A corpus the port's own authors wrote can only contain shapes they thought of,
and this one was measured to contain none that matter for the taint lane: an arm
emitting **no `unresolved-self-call` taint whatsoever** scored byte-identically
to master on all seven fixture projects
([note](../docs/notes/20260826-s112-effects-instrument.md)). So the default run
also measures `mastodon/app`, and `--scale` adds `gitlab-foss/lib`.

Their paths come from `sweep-corpora.yml` — the repo's single membership list
for external checkouts, shared with `fp_audit.py` — while
which of them this instrument uses, and why, lives in `effects_diff.py`'s
`REAL_PROJECTS`. A label that table names and the manifest does not carry is a
repo bug and hard-fails; a corpus the manifest carries that is not on this
machine is **SKIPPED loudly**, and the incompleteness rides on the `RESULT:`
line so a partial run cannot be quoted as a clean pass.

`rigor effects` needs a project and a sweep corpus is a plain tree, so each real
corpus is **copied into a temp project** with a synthesised `.rigor.yml` beside
it, removed afterwards. Copying rather than symlinking costs ~0.6 s and buys two
things: the checkout is only ever READ, so no run can leave residue in it; and
the temp project has no ancestor directory, so neither engine can discover a
config above the project root — `gitlab-foss/lib` really does sit one level under
a `.rigor.yml` with its own `paths:` and `plugins:`.

`effects-corpus/08_resolved` is the hand-written half of the same fix: the
`resolved`-bit shapes (parameter shape and arity on the CALLEE) and the
positions the reference's typer never visits, each method commented with the
property it discriminates.

`effects-corpus/11_super` pins `super` as a dispatch (upstream #446, reached by
the v0.3.8 repin). Its `Shapes` class is the part that BITES: every selector
there is deliberately absent from the parent, so the oracle taints
`unresolved-super` and an engine whose walk never reached the `super` — through
a `rescue`, an `ensure`, a string interpolation, a block, a block inside a
block, a `super`'s own block, kwargs, a conditional arm — claims exhaustiveness
the oracle does not, which is an OVER. `Resolvable` is the other direction: the
oracle resolves the parent through a superclass, an `include`d module and the
singleton chain and CONTRIBUTES its labels, which the port has no ancestry to do
and so records as UNDER.

Two of the fixture projects are **generated from the vendored effect data**, and
re-generating each is a gate of its own:

```sh
python3 harness/gen_effects_posture_corpus.py           # rewrite effects-corpus/05_posture
python3 harness/gen_effects_posture_corpus.py --check    # drift gate: bytes vs the catalogue
python3 harness/gen_effects_mutator_corpus.py           # rewrite effects-corpus/07_mutators
python3 harness/gen_effects_mutator_corpus.py --check    # drift gate: bytes vs the mutator sets
```

`effects-corpus/05_posture` probes every class of the vendored effect catalogue
(`crates/rigor-effects/vendor/effects/core.yml`) with a selector only a class
POSTURE could answer, plus row and universal controls.
`effects-corpus/07_mutators` probes every selector of the vendored by-reference
mutator sets (`crates/rigor-effects/vendor/effects/mutators.yml`) on each of the
four receiver shapes the ownership judgment separates, plus the type-free `[]=`
/ attribute-writer forms and two catalogue-derived control sections.

Both are generated because a hand-list of a vendored table goes stale silently
as the table moves with the pin — the hand-written corpus contained none of the
eight classes behind issue #106's live over-claim
([note](../docs/notes/20260826-s106-posture-over-fix.md)) and touched two of the
72 vendored mutator selectors
([note](../docs/notes/20260826-s110-mutator-corpus.md)).

## Ad-hoc probes and the review gate

`probe.py` runs one input on both engines, each in a fresh cwd. It compares
`check` diagnostics as full tuples (`-e`, `-f`, optionally inside a copy of a
project with `--dir`), or the raw stdout, stderr and exit code of any
subcommand (`--dir PROJ -- ARGS`). It shares `fp_audit.py`'s binary resolution
and reference paths, so it refuses a stale `target/release` build the same way.
It exits 1 on any difference.

`gate.sh` is the quick gate before each push: `docs_check.py`, `cargo test -p`
for the crates the branch changed, and `run_snapshot.rb`. It prints one line per
step and the tail of the first failure. The rest runs in CI on the draft PR.

## All-severity probes

```sh
mise exec ruby@4.0.5 -- python3 harness/severity_probes.py
```

`harness/severity_probes.py` runs the fixed rows in `harness/severity_probes/*.rb`
(sorted) through `harness/probe.py -f`, so each row compares the full diagnostic
tuple `(rule, line, column, severity, message)` **and** the exit code, with every
severity — `info` included. The fixture gate (`lib.rb` `PARITY_SEVERITIES`) and
the sweep (`fp_audit.py` `PARITY`) stay error/warning; this set is the
every-severity surface that gates `info` rows such as `suppression.unused`.

Row metadata lives in comment lines (kept after the source so the row's line
numbers stay identical to the standalone program):

- `# probe-project: <dir>` — a project directory under
  `harness/severity_probes/projects/`, passed to `probe.py` as `--dir` (it holds
  a `.rigor.yml` with `severity_profile:` / `severity_overrides:`).
- `# check-arg: <arg>` — repeatable; passed to `probe.py --check-arg` (in the
  `--check-arg=<arg>` form), which inserts it into both engines' `check` argv
  before `a.rb`, e.g. `--fail-on=warning`.
- `# expected-gap: <reason>` — marks a known ref-fires/port-silent divergence.
  Only that direction is excused (reference rendered not `silent`, port
  `silent`). A port-only row is always a failure, and a marker on a row that
  starts matching is a stale expected-gap and fails too, so the ratchet
  self-retires. The runner exits 0 when every row is `match` or an excused
  `expected-gap`, 1 on any divergence or stale marker, and 2 on a harness error
  (no JSON, missing project, unstable `--repeat N`).

It runs in the bump gate list (with a fresh `cargo build --release` and the
populated reference submodule), and locally before ready on a harness change; it
is not a CI job (a live two-engine probe needs both the reference and the built
binary). The pin's one expected-gap row is `17_unreachable_clause_info.rb`
(`flow.unreachable-clause` has no port emitter; the reference fires it at `info`
under `balanced`). Rows 02–04 and 16 are the `suppression.unused` gate for
the v0.5.1 pin: they match silently at the pin and must match once the rule
lands. Row 06 is the pin-flip row: at the pin both engines emit
`suppression.unknown-rule@1:7 [warning]` (the token matches no known rule
there), and at v0.5.1 the token becomes known so the row must match silent.

## Module splits

`split/` holds the tooling for move-only module splits: moving a file's
inline test modules out, extracting items into a child module, rustc-driven
import and visibility fixes, and the line-multiset proof that nothing but
scaffolding changed. It is how the #204 `lib.rs` split was done. Usage and
hazards are in [split/README.md](split/README.md).
