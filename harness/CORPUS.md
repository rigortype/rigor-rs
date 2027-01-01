# Corpus-scale tools

## Purpose

`harness/fp_audit.py` runs the reference and rigor-rs over real Ruby source,
compares the diagnostic sets, and surfaces **false positives**: diagnostics
rigor-rs emits that the reference does NOT. False positives are the gate — any
nonzero count fails the run. Coverage gaps (reference emits, rigor-rs misses)
are reported, and `--gaps` maps them per rule. `gap_census.py` buckets those
gaps by mechanism.

## How to run

From the repo root:

```sh
python3 harness/fp_audit.py --gaps --sweep          # the standing set (0 FP bar)
python3 harness/fp_audit.py reference/rigor/examples # any directories instead
```

### Environment variables

| Variable              | Default                                     | Purpose                                |
|-----------------------|---------------------------------------------|----------------------------------------|
| `REFERENCE_RIGOR_DIR` | `reference/rigor` (the PINNED submodule)    | The oracle. Pointing this at a working checkout compares against a different version — UPSTREAM.md hazard 3 |
| `SWEEP_CORPORA`       | `harness/sweep-corpora.yml`                 | Sweep manifest (`sweep-corpora-ci.yml` in CI) |
| `SWEEP_CORPORA_ROOT`  | the repo root                               | Root for repo-relative manifest `path` values |
| `RIGOR_RS_BIN`        | `target/release/rigor` (under repo root)    | Path to the rigor-rs binary. Same default in `fp_audit.py` and `gap_census.py` |

### Which binary IS rigor-rs

**`target/release/rigor`, for every corpus-scale tool** — `fp_audit.py`,
`gap_census.py`. Release is what every recorded sweep number was
measured with, and the sweep runs 9204 files through both implementations, where
a debug build costs several times more. The fixture harness (`harness/run.rb`,
`harness/lib.rb` — 76 tiny files in an edit-run loop) deliberately stays on
`target/debug/rigor`; it is a different loop with different economics.

A release binary older than the tree once measured two merged slices as
"closed nothing" ([note](../docs/notes/20260807-fp-audit-port-side-blind-spots.md)).
The corpus tools therefore share one contract:

* the binary is **auto-built when absent** (`cargo build --offline --release -p
  rigor-cli`) — unless `RIGOR_RS_BIN` was set explicitly, which is then required
  to exist;
* its **path and build time are printed in the run header**, so the measured
  binary is in the transcript rather than reconstructed days later;
* a binary under `target/` that is **older than the newest file under
  `crates/`** is REFUSED (exit non-zero, nothing measured). An explicit
  `RIGOR_RS_BIN` outside the repo is honoured as a deliberate choice; its
  staleness is not checked, and the header says so.

### A failed run is never a pass

False positives are `rigor-rs − reference`, so an empty *port* result makes the
FP count 0 by construction; an empty *reference* result turns all of rigor-rs's
output into phantom FPs. Both sides therefore report a batch failure as
**INVALID** — never as 0 — and any invalid comparison makes the whole run exit
non-zero, with `TOTAL FP candidates` marked `INCOMPLETE`.

What counts as a port-side failure: `rigor check` exits **1 iff at least one
ERROR-severity diagnostic was emitted**, else 0 — so a warning-only batch exits
0 *with* diagnostics on stdout. The failure signals are therefore an exit code
outside `{0, 1}` (64 usage, 101 panic, 127 not-found …) and stdout that is not a
JSON array. Exit code versus diagnostic-list emptiness is deliberately **not**
compared: warnings are a parity severity, so such a rule marks healthy
warning-only corpora INVALID, and it earns nothing — empty stdout already fails
the JSON parse.

## Corpora

The **standing sweep set** is read from `harness/sweep-corpora.yml`, the
single membership list for `harness/fp_audit.py --sweep` and
`harness/gap_census.py --sweep` (which reads it through `fp_audit.py`) — the
list a hand-typed command line drifted from, letting 24 false positives sit
unmeasured on corpora nobody had typed
([note](../docs/notes/20260731-survey-fp-triage-24.md)).
`harness/effects_diff.py` also reads it: it resolves the paths of the real
projects in its own standing set by LABEL from this manifest, so those paths
stay single-sourced too.

Each entry carries a `why:` recording what that corpus caught that no other
member catches. Add one only with such a reason; do not remove one because it is
currently quiet. A member absent on this machine is reported as `SKIPPED` — a
partial sweep must never read as a full one.

Without `--sweep`, `fp_audit.py` measures only the directories it is given;
with `--sweep`, extra directories run after the standing set. The
reference's own trees (`reference/rigor/examples`, `reference/rigor/lib/rigor/type`)
are not in the set; they move with the pin, so pass them by path when a change
touches what the examples exercise.

## Standing sweep-set baseline (2027-01-01, `v0.5.1`)

Reference at `v0.5.1` (`39fb67d80`), release binary at PR #1515's head.
**9,036 files, 0 FP candidates, 732 coverage gaps, 1614 / 2346 matched.**
The v0.5.1 reference retracts some v0.4.9 rows (gitlab-foss 1503 → 1500); the
port's new held/alias floors and `compact!` nil removal add 2 matched fixture
rows (run.rb 1425 / 1591, 165 gaps) with 0 unregistered FP. Gaps by rule:
`call.undefined-method` 481, `call.possible-nil-receiver` 135,
`call.argument-type-mismatch` 59, `flow.always-truthy-condition` 37,
`def.override-visibility-reduced` 13, `call.wrong-arity` 5,
`flow.dead-assignment` 2. Effects gate: `effects_diff.py` normal exit 0,
0 OVER / 0 DECLARED-MISMATCH (TOTAL MATCH=5852 UNDER=2264; snapshot
MATCH=660 UNDER=385). Oracle-row corpus: exit 0, match=371 ref-only=87
future-fp=21 gap=6 drift=0 fp=0 harness-error=0.

| corpus | files | reference | matched | coverage gaps |
|---|---|---|---|---|
| mastodon/app | 1293 | 454 | 410 | 44 |
| gitlab-foss/lib | 4892 | 1500 | 975 | 525 |
| survey/mail | 196 | 28 | 16 | 12 |
| survey/Ruby | 192 | 30 | 21 | 9 |
| survey/dependabot-core | 1864 | 217 | 136 | 81 |
| survey/concurrent-ruby | 345 | 58 | 11 | 47 |
| survey/net-ssh | 202 | 53 | 41 | 12 |
| survey/haml/lib | 52 | 6 | 4 | 2 |

## Standing sweep-set baseline (2026-12-25, `v0.4.9`)

Reference at `v0.4.9` (`d4a04a505`), release binary at PR #1406's head.
**9,036 files, 0 FP candidates, 430 coverage gaps, 1925 / 2355 matched.**
MATCHED equals the raw bump on every corpus: the bump's seven retraction
families (`docs/notes/20261225-repin-v049.md`) are all outside what these
corpora exercise, and none of the declines that closed them cost a row here.
Gaps by rule: `call.undefined-method` 192, `call.possible-nil-receiver` 142,
`call.argument-type-mismatch` 59, `flow.always-truthy-condition` 30,
`call.wrong-arity` 5, `flow.dead-assignment` 2.

| corpus | files | reference | matched | coverage gaps |
|---|---|---|---|---|
| mastodon/app | 1293 | 454 | 410 | 44 |
| gitlab-foss/lib | 4892 | 1503 | 1298 | 205 |
| survey/mail | 196 | 28 | 16 | 12 |
| survey/Ruby | 192 | 30 | 21 | 9 |
| survey/dependabot-core | 1864 | 217 | 134 | 83 |
| survey/concurrent-ruby | 345 | 64 | 10 | 54 |
| survey/net-ssh | 202 | 53 | 32 | 21 |
| survey/haml/lib | 52 | 6 | 4 | 2 |

## Standing sweep-set baseline (2026-11-05, `v0.4.7`)

Reference at `v0.4.7` (`f7595e28`), release binary at PR #481's head. **9,441
files, 0 FP candidates, 623 coverage gaps.** MATCHED equals the raw bump on every
corpus (gitlab 1078 → 1072 is the reference retracting 6 rows). The gap drop
(653 → 623) is on the reference side only.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1072 | 158 |
| survey/mail | 874 | 90 | 271 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 130 | 87 |
| survey/concurrent-ruby | 345 | 10 | 55 |
| survey/net-ssh | 202 | 27 | 26 |
| survey/haml/lib | 52 | 4 | 2 |

## Standing sweep-set baseline (2026-11-05, `v0.4.6`)

Reference at `v0.4.6` (`25e63773`), release binary at PR #478's head. **9,441
files, 0 FP candidates, 653 coverage gaps.** MATCHED drops on mail (9611 → 90) and
dependabot (169886 → 130) because the reference retracted those rows (#2183); the
port retracts them too. The raw bump's matched counts are identical.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1078 | 158 |
| survey/mail | 874 | 90 | 278 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 130 | 90 |
| survey/concurrent-ruby | 345 | 10 | 75 |
| survey/net-ssh | 202 | 27 | 26 |
| survey/haml/lib | 52 | 4 | 2 |

## Standing sweep-set baseline (2026-11-04, `v0.4.5`)

Reference at `v0.4.5` (`56cbfce6`), release binary at PR #475's head. **9,441
files, 0 FP candidates, 650 coverage gaps.** The raw bump also had 0 FP, and
MATCHED equals `v0.4.4` on every corpus. Both gap drops (gitlab −2, mail −26)
are reference retractions.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1078 | 157 |
| survey/mail | 874 | 9611 | 276 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 169886 | 89 |
| survey/concurrent-ruby | 345 | 10 | 74 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 4 | 4 |

## Standing sweep-set baseline (2026-11-04, `v0.4.4`)

Reference at `v0.4.4` (`c9f6388d`), release binary at PR #471's head. **9,441
files, 0 FP candidates, 678 coverage gaps.** The raw bump also had 0 FP, and
MATCHED is identical to `v0.4.3` on every corpus. Every gap delta (gitlab +1,
mail +3, concurrent-ruby −18) comes from the reference's own count.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1078 | 159 |
| survey/mail | 874 | 9611 | 302 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 169886 | 89 |
| survey/concurrent-ruby | 345 | 10 | 74 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 4 | 4 |

## Standing sweep-set baseline (2026-11-04, `v0.4.3`)

Reference at `v0.4.3` (`8ad37954`), release binary at PR #466's head. **9,441
files, 0 FP candidates, 692 coverage gaps.** The raw bump had **2 FP
candidates** (gitlab `until_executed.rb:26:42`, net-smtp `smtp.rb:711:22`),
both from upstream #1837. Compared with `v0.4.2`, gitlab and mail each lost one
MATCHED row: the reference retracted it. MATCHED is identical between the raw
bump and the fix.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1078 | 158 |
| survey/mail | 874 | 9611 | 299 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 169886 | 89 |
| survey/concurrent-ruby | 345 | 10 | 92 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 4 | 4 |

## Standing sweep-set baseline (2026-11-04, `v0.4.2`)

Reference at `v0.4.2` (`3d29b126`), release binary at PR #460's head. **9,441
files, 0 FP candidates, 696 coverage gaps.** The raw bump measured **9,334 FP
candidates**, all `call.unresolved-toplevel`: #1683 (`main`'s private methods)
and #1706 (a top-level `include` mixes into `Object`). MATCHED fell where
v0.4.2 retracted rows: mail −36, Ruby −2, dependabot −3,613, concurrent −5,689,
and haml −1. Every port row is also a v0.4.1 reference row, and the rows both
references emit but the port does not are exactly the gap set.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 16 |
| gitlab-foss/lib | 4676 | 1079 | 159 |
| survey/mail | 874 | 9612 | 301 |
| survey/Ruby | 192 | 21 | 9 |
| survey/dependabot-core | 1864 | 169886 | 89 |
| survey/concurrent-ruby | 345 | 10 | 92 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 4 | 4 |

## Standing sweep-set baseline (2026-11-04, `v0.4.1`)

Same tool, reference at `v0.4.1` (`8a5d6e2c`), release binary at PR #456's
head. **9,441 files, 0 FP candidates, 768 coverage gaps.** The raw bump
measured **35 FP candidates**, all `def.override-visibility-reduced`, and each
one had been a matched row at `v0.4.0`. MATCHED fell by exactly those 35:
mastodon 420→410, gitlab 1088→1079, mail 9649→9648, concurrent 5714→5699.
The fix removed the 35 FPs and lost no matched row.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 410 | 15 |
| gitlab-foss/lib | 4676 | 1079 | 144 |
| survey/mail | 874 | 9648 | 303 |
| survey/Ruby | 192 | 23 | 9 |
| survey/dependabot-core | 1864 | 173499 | 172 |
| survey/concurrent-ruby | 345 | 5699 | 95 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 5 | 4 |

## Standing sweep-set baseline (2026-11-04)

`python3 harness/fp_audit.py --gaps --sweep`, reference pinned at `v0.4.0`
(`07f49bdb`), vendored rbs 4.2.0, release binary at PR #445's head. **9,441
files, 0 FP candidates, 779 coverage gaps.** The raw bump measured **2 FP
candidates** (mail `file_delivery.rb:28:16`, concurrent-ruby
`numeric_cas_wrapper.rb:13:66`), both from upstream `1be2fd0b` (#1453).
MATCHED counts are identical between the raw bump and the fix on every corpus;
the fix removed exactly the two FP rows.

| corpus | files | matched | coverage gaps |
|---|---|---|---|
| mastodon/app | 1236 | 420 | 16 |
| gitlab-foss/lib | 4676 | 1088 | 149 |
| survey/mail | 874 | 9649 | 308 |
| survey/Ruby | 192 | 23 | 9 |
| survey/dependabot-core | 1864 | 173499 | 172 |
| survey/concurrent-ruby | 345 | 5714 | 95 |
| survey/net-ssh | 202 | 157 | 26 |
| survey/haml/lib | 52 | 5 | 4 |

## Standing sweep-set baseline (2026-09-25)

`python3 harness/fp_audit.py --gaps --sweep`, reference pinned at upstream master
`e59b7b89`, vendored rbs 4.2.0, release binary at the `upstream-pin-master-e59b7b89`
merge of both families. **9,337 files, 0 FP candidates, 3,829 coverage gaps**
(`gap_census.py --sweep` agrees). The raw bump measured **9 FP candidates**, all
`call.unresolved-toplevel` inside rspec's `class_eval` blocks in mail's
`vendor/bundle` (`ee33407e`, #1135). MATCHED counts are unchanged from the raw bump
on every corpus.

| corpus | files | matched | coverage gaps | (was, `v0.3.9`) |
|---|---|---|---|---|
| mastodon/app | 1236 | 420 | 18 | 18 |
| gitlab-foss/lib | 4676 | 1087 | 156 | 162 |
| survey/mail | 874 | 6647 | **3344** | 379 |
| survey/Ruby | 192 | 14 | 20 | 22 |
| survey/dependabot-core | 1781 | 156703 | 170 | 187 |
| survey/concurrent-ruby | 345 | 5715 | 97 | 97 |
| survey/net-ssh | 181 | 125 | 20 | 25 |
| survey/haml/lib | 52 | 5 | 4 | 2 |

**mail's +2,965 is one family, not a regression.** Upstream `fb781023` moved
`def`s written inside `X.class_eval do … end` off the toplevel def table, so the
reference now fires `expect` ×2,915 and `to` ×87. The port keeps the old phantom
entries and stays silent (#141). Excluding that family, the total is 827 against
892.

## Standing sweep-set baseline (2026-09-21)

`python3 harness/fp_audit.py --gaps --sweep`, reference pinned at `v0.3.9`
(`d0c370f7`), vendored rbs 4.2.0, release binary at the `upstream-pin-v0.3.9`
merge of all three retraction families. **9,337 files, 0 FP candidates, 892
coverage gaps** (`gap_census.py --sweep` agrees: 892). The raw bump — same
reference, port unchanged from `v0.3.8` — measured **4 FP candidates**: three the
fixture harness saw (`6cde8381` #657 ×2, `152f7c9f` #883 ×1) and one only the
sweep could (`1ad7351e` #580, gitlab-foss
`lib/gitlab/duo_agent_platform/config.rb:98`).

| corpus | files | coverage gaps | (was, `v0.3.8`) | wall, reference |
|---|---|---|---|---|
| mastodon/app | 1236 | 18 | 20 | 11 s |
| gitlab-foss/lib | 4676 | 162 | 163 | 44 s |
| survey/mail | 874 | 379 | 391 | **37 s** (was 4,737 s) |
| survey/Ruby | 192 | 22 | 31 | 8 s |
| survey/dependabot-core | 1781 | 187 | 73 | 47 s |
| survey/concurrent-ruby | 345 | 97 | 96 | 9 s |
| survey/net-ssh | 181 | 25 | 25 | 5 s |
| survey/haml/lib | 52 | 2 | 0 | 2 s |

**The two columns are not comparable corpus-for-corpus**: the survey checkouts
themselves grew since 2026-09-09 (dependabot-core 1,650 → 1,781 files, net-ssh
180 → 181, haml 51 → 52), which is most of dependabot's +114. The FP column is
what the gate reads, and it is 0 at both pins.

**The 80-minute sweep budget is GONE.** Upstream #874 (the mutual-recursion memo)
fixed the `v0.3.7` regression that made rufo's `formatter.rb` take over an hour:
the `mail` corpus's reference arm went **2,162 s → 37 s**, and the whole sweep
now runs in under three minutes. Run `fp_audit.py` and `gap_census.py`
back-to-back; there is no longer a reason to parallelise them.

**Read the per-corpus MATCHED counts, not only the FP count.** A port fix that
over-declines passes the 0-FP gate while costing coverage, and the first cut of
the #580 port did exactly that — mastodon 420 → 419 matched, one row
(`application_helper.rb:180`) lost to a join that collapsed to untyped where the
reference re-joins. After the fix every corpus's matched count is unchanged
except gitlab-foss, which loses precisely the one FP row (1,088 → 1,087).

## Standing sweep-set baseline (2026-09-09)

`python3 harness/fp_audit.py --gaps --sweep`, reference pinned at `v0.3.8`
(`ffb456b0`), vendored rbs 4.2.0, release binary at the `upstream-pin-v0.3.8`
merge of all six retraction families. **9204 files, 0 FP candidates, 799
coverage gaps** (`gap_census.py --sweep` agrees: 799). The raw bump — same
reference, port unchanged from `v0.3.4` — measured **12 FP candidates**, five of
them the fixture harness's F-A family and seven in two families only the sweep
could see (#627 dead version-guard arms ×6, #540 mutated literal constants ×1);
see [pin note](../docs/notes/20260909-repin-v038.md) § 4.

| corpus | files | coverage gaps | (was, `v0.3.4`) | wall, reference |
|---|---|---|---|---|
| mastodon/app | 1236 | 20 | 16 | 18 s |
| gitlab-foss/lib | 4676 | 163 | 172 | 104 s |
| survey/mail | 874 | 391 | 432 | **4,737 s** |
| survey/Ruby | 192 | 31 | 30 | 8 s |
| survey/dependabot-core | 1650 | 73 | 84 | 40 s |
| survey/concurrent-ruby | 345 | 96 | 61 | 9 s |
| survey/net-ssh | 180 | 25 | 25 | 5 s |
| survey/haml/lib | 51 | 0 | 0 | 2 s |

Gaps moved 820 → 799 with the pin, not with the port: the port's own fixes
removed exactly the 12 FP rows and no matched row (per-corpus gap counts are
identical before and after the six fixes). concurrent-ruby's +35 and
mastodon's +4 are new `v0.3.7` reference diagnostics; mail's −41 and
dependabot's −11 are retractions the port never emitted.

**The `mail` corpus costs 70–80 minutes at THIS pin** (130 s at `v0.3.4`): one
vendored file, `rufo-0.18.2/lib/rufo/formatter.rb`, does not finish in 25 minutes on
the `v0.3.8` reference alone — an upstream performance regression bisected to
`acd35612` (PR #547), reported as
[feedback batch 4](../docs/notes/20260909-upstream-feedback-batch4.md) § 1. Budget
~80 minutes for `--sweep` and run `gap_census.py --sweep` in parallel rather than
after it. **It is already fixed upstream** (#872 / PR #874, the mutual-recursion
memo): measured 2026-09-09 on master `80b086a5`, that file checks in **3 s** and this
corpus's reference arm in **39 s against 2,162 s at the pin** — so the budget lapses
at the next bump ([survey](../docs/notes/20260909-survey-v038-master.md)).

## Standing sweep-set baseline (2026-08-23)

`python3 harness/fp_audit.py --gaps --sweep`, reference pinned at `v0.3.4`,
vendored rbs 4.1.1. **9204 files, 0 FP candidates, 820 coverage gaps.** Coverage
gaps are the sound-subset side of ADR-0002 and are expected:

| corpus | files | coverage gaps | (was, `v0.3.2`) | (was, `v0.3.1`) |
|---|---|---|---|---|
| mastodon/app | 1236 | 16 | 13 | 48 |
| gitlab-foss/lib | 4676 | 172 | 170 | 328 |
| survey/mail | 874 | 432 | 439 | 540 |
| survey/Ruby | 192 | 30 | 30 | 30 |
| survey/dependabot-core | 1650 | 84 | 81 | 81 |
| survey/concurrent-ruby | 345 | 61 | 80 | 86 |
| survey/net-ssh | 180 | 25 | 26 | 75 |
| survey/haml/lib | 51 | 0 | 2 | 5 |

**The 0 FP in this row was not free.** The raw `v0.3.2 → v0.3.4` pin bump
measured **50 FP candidates** — 48 from upstream #319 (`Class.new do … end` is a
class body, so `call.unresolved-toplevel` can no longer fire in one) and 2 from
#318 (`defined?`'s operand is not evaluated). Both are upstream *retractions*:
rigor-rs's output did not change, the oracle's did. Neither was visible in the
fixture-harness snapshot diff, which showed exactly ONE new reference
diagnostic. [pin note](../docs/notes/20260823-repin-v034.md).

The `v0.3.1` column is the 2026-07-31 baseline (1193 gaps; 1125 by the time of
the 08-08 slices). Almost all of the drop to `v0.3.2` is upstream RETRACTING
diagnostics, not the port gaining coverage: `v0.3.2`'s #297 requires a nameable
non-nil arm before a possible-nil witness, which is the position
[Tier B/C](../docs/notes/20260717-tier-bc-track-closed.md) had already argued.
Read the total as "what the oracle now claims", not as progress.
[pin note](../docs/notes/20260809-repin-v032.md).

Note what this measurement CANNOT see: both sides run from a clean cwd
(core+stdlib only), so no project-`sig/` behaviour is exercised. Use a
hand-built project for that — see
[note](../docs/notes/20260731-head-survey-and-set-op-folds.md).

## Historical run results (2026-06-26, Audit R4)

The original three-corpus run that commissioned this harness. Kept as the record
of what it was built to prove; the live numbers are the baseline above.


### Corpus 1 — rigor/examples
| Metric                    | Value |
|---------------------------|-------|
| Files scanned             | 32    |
| Reference diagnostics     | 19    |
| rigor-rs diagnostics      | 11    |
| Matched                   | 11    |
| Coverage gaps (missing)   | 8     |
| Coverage %                | 57.9% |
| **False positives**       | **0** |

### Corpus 2 — rigor/lib/rigor/type
| Metric                    | Value  |
|---------------------------|--------|
| Files scanned             | 23     |
| Reference diagnostics     | 0      |
| rigor-rs diagnostics      | 0      |
| Matched                   | 0      |
| Coverage gaps (missing)   | 0      |
| Coverage %                | 100.0% |
| **False positives**       | **0**  |

### Corpus 3 — mastodon/app/models
| Metric                    | Value |
|---------------------------|-------|
| Files scanned             | 60    |
| Reference diagnostics     | 36    |
| rigor-rs diagnostics      | 27    |
| Matched                   | 26    |
| Coverage gaps (missing)   | 10    |
| Coverage %                | 72.2% |
| **False positives**       | **1** |

#### False positive detail

| Field        | Value                                             |
|--------------|---------------------------------------------------|
| File         | `mastodon/app/models/async_refresh.rb`            |
| Location     | line 73, col 7                                    |
| Rule         | `call.undefined-method`                           |
| Message      | `undefined method 'to_json' for Hash`             |
| Method       | `to_json`                                         |
| Receiver     | `Hash`                                            |

**Root cause:** rigor-rs's RBS index (`crates/rigor-index/src/rbs.rs`) only
loads files from `core/*.rbs`.  `Hash#to_json` is defined in the `json` stdlib
extension RBS (`stdlib/json/0/json.rbs`), which adds `to_json` to Hash, Array,
Integer, Float, String, NilClass, TrueClass, FalseClass, Symbol, etc.  Because
that file is never loaded, the index considers `Hash#to_json` absent and emits a
false positive.  The reference loads the full `stdlib/` tree and correctly
suppresses the diagnostic.

**Fix direction:** add `stdlib/json/0/json.rbs` (or the full `stdlib/` dir) to
the `CURATED_FILES` list in `crates/rigor-index/src/rbs.rs`, OR expand the
curation strategy to include known stdlib extensions that patch core types.

### Grand totals

| Metric                    | Value |
|---------------------------|-------|
| Total files scanned       | 115   |
| Total ref diagnostics     | 55    |
| Total rigor-rs diags      | 38    |
| Matched                   | 37    |
| Coverage gaps (missing)   | 18    |
| Grand coverage %          | 67.3% |
| **Total false positives** | **1** |
