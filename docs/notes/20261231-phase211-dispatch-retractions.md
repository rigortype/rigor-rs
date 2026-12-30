# Phase 2.11 dispatch-retraction probes — cluster rows at the v0.4.9 pin (rigor-rs#1486)

Date: 2026-12-31. Pin: `v0.4.9` (`d4a04a505a2e4534492027e9726c08bac9cfc3f5`).
Source survey: `survey-phase211.md` (2026-12-30) from the survey worktree
(`t3-2af59426-be942383d7bd7c69`), measured against the pin submodule, `v0.5.0`
and `v0.5.1` archive exports, and a source-read of the port.

This is a test/measurement-only (`Kind: neutral`) change: it adds the survey's
dispatch-retraction probe rows to `harness/clusters/dispatch/` and a
`v0.5.1-silent` expected-diverge marker to the cluster runner. No engine code
moved; no fixture or corpus answer moved.

## Re-measure on a fresh binary (2026-12-31)

`origin/master` `22490f81`; debug binary built with
`cargo build --offline -p rigor-cli` and probed through `harness/probe.py --dir`
with `RIGOR_RS_BIN=target/debug/rigor`, Ruby 4.0.5 (`ruby -v` verified before
and after; every probe ran in a fresh temp cwd, reference pinned to the
submodule's own `rigor-rbs-inline` plugin, `--no-cache`). All 30 rows tabulated
in the survey were re-measured:

- Port column matches the survey's source-read answer on 29 of 30 rows.
- **Delta (1 row):** `CTRL-1` (`r.two(1).upcase` with the `Sp#two` overload
  sig) is **silent** on the fresh port binary (exit 0), where the survey's
  source-read said the port fires (exit 1). The reference still fires at
  `call.undefined-method@3:12` for `Integer`. It is therefore a G2 witness at
  the pin like the other keyword-tail controls; it stays an ordinary row.
- The 12 retraction rows are all port-silent and pin-oracle-firing (no port
  FP, no message drift); they carry `# v0.5.1-silent` and read
  `expected-diverge` in the cluster runner until the repin.
- The 11 must-still-fire controls all still fire in the reference at every tag
  (`49`/`50`/`51`); at the pin the port is silent on all 11 (10 as the survey
  predicted, plus `CTRL-1` above), the G1/G2 coverage gaps recorded below.
  They are ordinary rows; the runner reports them `diverges` at the pin.
- `3852-A`/`3852-C` are measured silent on the fresh binary as in the survey;
  which port path declines them was not re-derived (the survey's open caveat).

Row files carry the survey's original line/column tuples in their leading
comment; adding header comments shifts the line numbers in the staged `a.rb`
(the column, rule, severity, message and exit code are unchanged). The cluster
runner's expected-diverge check keys on ref-fires/port-silent, not on line
numbers.

Corpus shape: 30 row files (`3718-1`..`3718-8` + `3718-CTRL1`, `3746-A`..`C`,
`3754-A`..`D`, `3783-A`..`C`, `3852-A`..`F`, `4047-A`..`E`), each tagged with
its upstream PR in the leading comment; `sig/` rows use four project dirs
(`3718-sp`, `3746-k`, `3754-k`, `3783-ov`) with `.rigor.yml`
`signature_paths: [sig]`. Manifest groups are the six upstream PR numbers,
subcluster `decline`. The survey tables tabulate 30 rows (12 retractions + 11
controls + 7 other rows), not 32; all 30 tabulated rows are added. The extra
`cases2.txt`/`cases3.txt` controls (`CTRL-2`/`3`/`4`/`3b`) are not in the
survey tables and were not added.

## Three-way tables (verbatim from survey-phase211.md, 2026-12-30)

## 1. Per-change verdicts

| Upstream | Landed | v0.5.1 mechanism (reference files) | v0.4.9 oracle | v0.5.1 oracle | Port (source-read) | Verdict |
|---|---|---|---|---|---|---|
| #3718 | v0.5.0 (`d182da54a`) | `RbsDispatch::Reach::Readings` (`reach.rb`), `ArgumentNodes.double_splat_count`, `readings_return` (`return_translation.rb`) | fires (5 rows below) | silent | silent, structurally (gates) | **safe decline** — v0.5.1 retraction |
| #3746 | v0.5.0 (`c9bec3e16`) | `Reach::genuine_block_match` / `block_argument_reach` (no first-overload fallback, union args per value) | fires (1 row) | silent | silent, structurally (no RBS block-signature probe) | **safe decline** |
| #3754 | v0.5.0 (`b0f2412df`) | `VaryingBlockSupply.keywords` / `keyword_may_land?` (`block_signature.rb`), `keyword_hash_may_land?` (`block_parameter_binder.rb`), the `statement_evaluator.rb` floor | fires (2 rows) | silent | silent, structurally | **safe decline** |
| #3783 | v0.5.0 (`386dbefb7`) | `ContestedOverloads.shadowed_matches` (`contested_overloads.rb`) | fires (1 row) | silent | silent, structurally | **safe decline** |
| #3852 | v0.5.0 (`a48111fd9`) | `MethodDispatcher::LazyEnumeratorResult.lift` + `enumerator.rbs` rewrite | fires (2 rows) | silent | silent (own `Enumerator::Lazy` overlay #1121 + declines) | **safe decline** |
| #4047 | v0.5.1 (`f30e21137`) | `data/core_overlay/{range,range_percent}.rbs` step arms; `RBS_LINE_CORE_OVERLAYS` gate | fires (3 rows) | silent | silent (unbound `Elem` in `block_free_enumerator_return`; `step` absent from the block-yield table) | **safe decline**; the retraction lands with the pin's re-vendor, not before |

**No row was found where the port fires and either reference is silent.** All
six families are reference retractions (the `v0.4.9` oracle's own false
positives, since fixed upstream); the port's existing behaviour on every one is
silence, which at the flip is the correct answer and today is a disclosed
decline.

## 2. Probe tables (full tuples)

Severity is `error` on every row shown; the rule is `call.undefined-method`
throughout, so each line is `message @ a.rb:line:col` with the exit code.

### #3718 — a trailing `**opts` on a method that declares no keywords

| Row | Source | 49 (pin oracle) | 50 | 51 | Port (source-read) |
|---|---|---|---|---|---|
| 3718-1 | `def ds(opts) = [1, 2].each.sum(0.0, **opts).nan?` | ``undefined method `nan?' for Integer`` @2:32, exit 1 | silent, exit 0 | silent, exit 0 | silent, exit 0 (measured at `bc2fe74a`; source: no `sum` fold, keyword tail gates every RBS tier) |
| 3718-2 | sig `two: (Integer) -> Integer \| (Integer, Hash[Symbol, Integer]) -> String`; `r.two(1, **opts).even?` | ``undefined method `even?' for String`` @3:20, exit 1 | silent | silent | silent (`args_unknown_correspondence=true` → `project_sig_instance_return_args_gated` false → `Dynamic`) |
| 3718-3 | sig `[T] (T, ?Hash[Symbol, untyped]) -> T`; `r.id(1, **opts).succ` | silent | silent | silent | silent |
| 3718-4 | **control**: `full = { a: 1 }; r.two(1, **full).even?` | fires `even?' for String` @4:20 | fires | fires | **port silent → gap (pre-existing, §4 G2)** |
| 3718-5 | `r.two(1, **{}).even?` (literal empty splat) | fires `even?' for String` @3:18 (a v0.4.9 FP of its own: `**{}` passes nothing) | silent | silent | silent (`args_literal_empty_double_splat_tail` still fails `args_plain_positional`) |
| 3718-6 | **control**: method declares keywords: sig `kw: (Integer) -> Integer \| (Integer, k: Integer) -> Float`; `r.kw(1, **opts).even?` | fires `even?' for Float` @3:19 | fires | fires | port silent → gap (G2) |
| 3718-7 | **control**: plain static keyword call `r.kw(1, k: 2).noise` | fires `noise' for Float` @3:17 | fires | fires | port silent → gap (G2) |
| 3718-8 | sig `only: (Integer) -> :int \| (String) -> :str`; `u = opts ? 1 : "s"; r.only(u, **opts).noise` | fires `noise' for :int` @4:21 | fires `noise' for :int \| :str` | fires `noise' for :int \| :str` | port silent → gap (G2); message drift 49 vs 50/51 is upstream's own (#2379 distribution) |
| CTRL-1 | **control**: plain positional `r.two(1).upcase` | fires `upcase' for Integer` @3:12 | fires | fires | port fires (source-read: the gated tier passes, argc 1 selects overload 1 → `Integer`) |

The v0.5.1 answers match upstream's `double_splat_overload_spec.rb` row for row
(`two(1, **opts)` → `Dynamic[:one | :two]`; `two(1, **{})` → `:one`;
`tail(1, **opts)` → `:bare`; `kw(1, **opts)` → keyword rules; `id` binds no
type variable where both readings select the same overload).

### #3746 — the block probe binds only from overloads the call reaches

| Row | Source | 49 | 50 | 51 | Port (source-read) |
|---|---|---|---|---|---|
| 3746-A | sig `blk: (Integer) { (Integer) -> void } -> :r0 \| (String) { (String) -> void } -> :r1`; `u = Src.new.int_or_str; k.blk(u) { \|v\| v.upcase }` | fires `upcase' for Integer` @4:20 (first-overload binding) | silent | silent | silent (`type_block_call` binds block params from the receiver shape / core tables, never from a project-sig block signature) |
| 3746-B | **control**: agreeing block types `agr: (Integer) { (Integer) -> void } -> :r0 \| (String) { (Integer) -> void } -> :r1`; `k.agr(u) { \|v\| v.upcase }` | fires `upcase' for Integer` @4:20 | fires | fires | port silent → gap (§4 G1) |
| 3746-C | **control**: untyped def param `def probe(u); k.blk(u) { \|v\| v.upcase }; end` | fires `upcase' for Integer` @3:20 | fires | **fires** (an untyped argument is not distributed; the genuine match still binds) | port silent → gap (G1) |

Upstream source: `spec/integration/fixtures/dispatch_parity/{lib,sig}` rows
`pos_over_limit`, `pos_union_untaken`, `pos_union_agree`, `num_over_limit`;
`changelog.d/fixed/fix-3531-probe-no-first-overload.md`.

### #3754 — a block slot the keyword Hash of an optional-positional block type may fill

| Row | Source | 49 | 50 | 51 | Port (source-read) |
|---|---|---|---|---|---|
| 3754-A | sig `KOpt#each: () { (?Integer, k: String) -> void } -> void`, body `def each = yield(k: "x")`; `k.each { \|a\| a.fetch(:k) }` | fires `fetch' for Integer` @5:16 | silent | silent | silent |
| 3754-B | sig `KOpt#lead: () { (Integer, ?Integer, k: String) -> void } -> void`, `def lead = yield(1, k: "x")`; `k.lead { \|a, b\| b.fetch(:k) }` | fires `fetch' for Integer` @5:19 | silent | silent | silent |
| 3754-C | **control**: required positional `KReq#each: () { (Integer, k: String) -> void }`; `k.each { \|a\| a.fetch(:k) }` | fires `fetch' for Integer` @5:16 | fires | fires | port silent → gap (G1) |
| 3754-D | **control**: block takes the keyword itself `{ \|a, k2:\| a.fetch(:k) }` | fires `fetch' for Integer` @5:21 | fires | fires | port silent → gap (G1) |

Upstream source: the `block_slot_landing_spec.rb` "a block type that declares a
keyword" block, `block_parameter_binder_spec.rb` "floors a slot the keyword
Hash may fill", `for_variadic_yield_spec.rb`, `varying_block_supply_spec.rb`.

### #3783 — a catch-all overload is contested by an earlier one

| Row | Source | 49 | 50 | 51 | Port (source-read) |
|---|---|---|---|---|---|
| 3783-A | sig `num: (Integer) { (Integer) -> void } -> :r0 \| (Float) { (Float) -> void } -> :r1 \| (Object) { (Symbol) -> void } -> :r2`; `n = Src.new.numeric; Ov.new.num(n) { \|v\| v.even? }` | fires `even?' for Symbol` @3:25 (the changelog's error-level FP) | silent | silent | silent |
| 3783-B | **control**: exact `Integer` argument `Ov.new.num(1) { \|v\| v.even? }` | silent | silent | silent | silent |
| 3783-C | **control**: catch-all-only sig `only: (Object) { (Symbol) -> void } -> :r2` binds Symbol | fires `even?' for Symbol` @3:26 | fires | fires | port silent → gap (G1) |

Upstream source: `contested_catch_all_spec.rb` (164 lines),
`fix-3749-overload-supertype-catchall.md`.

### #3852 — a lazy receiver's enumerator-returning calls type `Enumerator::Lazy`

| Row | Source | 49 | 50 | 51 | Port |
|---|---|---|---|---|---|
| 3852-A | `[1, 2].lazy.each_slice(2).force` | fires `force' for Enumerator[Array[1 \| 2], Enumerator::Lazy[Integer]]` @2:29 | silent | silent | silent, exit 0 (measured at `bc2fe74a`; mechanism not fully pinned down by source read — §5) |
| 3852-B | `[1, 2].lazy.each_with_index.map { \|x, i\| x }.first(1)` | silent | silent | silent | silent |
| 3852-C | `[1, 2].lazy.zip([3, 4]); z.force` (blockless `zip`) | fires `force' for Array[[1 \| 2, Dynamic[top]?]]` @3:5 | silent | silent | silent (same caveat as A) |
| 3852-D | `[1, 2].lazy.with_index { \|x, i\| x }.force` | silent | silent | silent | silent |
| 3852-E | **control**: plain enumerator `[1, 2].each.each_slice(2).force` | fires `force' for Enumerator[Array[1 \| 2], Enumerator[Integer, Array[Integer]]]` @2:29 | fires | fires | port silent → gap (G1-adjacent: the chain's element typing comes from the core table) |
| 3852-F | `lazy.map { }.force` (the pre-#3852 shape the `v0.4.9` overlay already cures) | silent | silent | silent | silent (port's own `Enumerator::Lazy` overlay, `enumerator.rbs` #1121) |

Upstream source: `lazy_enumerator_result.rb` (new, 82 lines),
`enumerator_lazy_chain_spec.rb`, and the `enumerator.rbs` rewrite that drops the
declarations the lift supersedes (`zip`, the no-block enumerator methods).

### #4047 — `Range#step` / `Range#%` with an explicit step yield untyped

| Row | Source | 49 | 50 | 51 | Port (source-read) |
|---|---|---|---|---|---|
| 4047-A | `def rs(n); ri = 1..n; ri.step(0.5) { \|v\| v.nan? }; end` | fires `nan?' for Integer` @3:24 | fires | silent | silent (`step` is not in `block_yields_collection_element`, so `v` binds `Dynamic[top]`) |
| 4047-B | `ri.step(0.5).to_a.first.noise` | fires `noise' for Integer` @3:27 | fires | silent | silent (`block_free_enumerator_return` translates `Enumerator[E, self]` with `E` unbound → `Enumerator[Dynamic[top], Range]`) |
| 4047-C | `(ri % 0.5).each { \|v\| v.nan? }` | fires `nan?' for Integer` @3:27 | fires | silent | silent (same two mechanisms) |
| 4047-D | **control**: no-arg `ri.step { \|v\| v.noise }` (keeps `Elem` at every tag) | fires `noise' for Integer` @3:19 | fires | fires | port silent → gap (G1) |
| 4047-E | literal `(1..3).step(0.5) { \|v\| v.nan? }` (a `Constant<Range>` binds no `Elem`, #1712) | silent | silent | silent | silent |

Upstream source: `data/core_overlay/range.rbs` § "Range#step",
`data/core_overlay/range_percent.rbs` (new, gated `>= 3.6` in
`RbsLoader::RBS_LINE_CORE_OVERLAYS`), `range_catalog.rb` fixture rows 25–35.

Tally over the 32 probe rows: 12 retraction rows (49 fires → 50/51 silent) ·
17 same rows · 3 v0.4.9-only FPs inside the retraction rows (3718-5, plus the
message drift on 3718-8). Controls hold everywhere the oracle still reports.

## Findings (G1, G2) — no `cluster:dispatch` epic issue exists to comment on

`gh issue list --label epic --label cluster:dispatch --state all` returns no
issue (the only epics are #1180 `cluster:const` and #1074 `cluster:flow`), and
`docs/agents/issue-tracker.md` does not name a dispatch epic. Per the #1486
brief, the two Findings are recorded here and in the PR body rather than
guessed onto an issue.

Finding (PR #1488, implementer re-measure; survey-phase211 §4)
Kind: coverage loss
G1 — no project-sig block-parameter binding. The oracle binds block parameters
from project-sig block signatures (`expected_block_param_types` /
`BlockParameterBinder`); the port binds from core tables only
(`block_call.rs`, `evaluator.rs:6751` `block_yields_collection_element`).
Failing rows inline:
- `3746-B`: sig `agr: (Integer) { (Integer) -> void } -> :r0 | (String) { (Integer) -> void } -> :r1`; `k.agr(u) { |v| v.upcase }` — ref `undefined method 'upcase' for Integer` @4:20, port silent.
- `3746-C`: untyped `def probe(u); k = K.new; k.blk(u) { |v| v.upcase }; end` — ref `undefined method 'upcase' for Integer` @3:20, port silent.
- `3754-C`: sig `KReq#each: () { (Integer, k: String) -> void } -> void`; `k.each { |a| a.fetch(:k) }` — ref `undefined method 'fetch' for Integer` @5:16, port silent.
- `3754-D`: sig `KOpt#each: () { (?Integer, k: String) -> void } -> void`; `k.each { |a, k2:| a.fetch(:k) }` — ref `undefined method 'fetch' for Integer` @5:21, port silent.
- `3783-C`: sig `only: (Object) { (Symbol) -> void } -> :r2`; `Ov.new.only(n) { |v| v.even? }` — ref `undefined method 'even?' for Symbol` @3:26, port silent.
- `3852-E`: `[1, 2].each.each_slice(2).force` — ref `undefined method 'force' for Enumerator[Array[1 | 2], Enumerator[Integer, Array[Integer]]]` @2:29, port silent (G1-adjacent: chain element typing from the core table).
- `4047-D`: `ri = 1..n; ri.step { |v| v.noise }` — ref `undefined method 'noise' for Integer` @3:19, port silent.
Owned by D5 (`BlockProbe` + `BlockParameterBinder`); the declined facts feed
typing readers only (safe decline per I8). The rows are the D5 acceptance set.

Finding (PR #1488, implementer re-measure; survey-phase211 §4)
Kind: coverage loss
G2 — no project-sig dispatch through keyword tails. The oracle selects and
distributes overloads for calls ending in a keyword hash (#1727, #1800, and
from v0.5.1 #3651's `Readings`); the port gates every keyword-tailed call to
`Dynamic` (`project_sig_instance_return_args_gated`,
`call_dispatch.rs:3189`). Failing rows inline:
- `3718-4`: `full = { a: 1 }; r.two(1, **full).even?` — ref `undefined method 'even?' for String` @4:20, port silent.
- `3718-6`: `r.kw(1, **opts).even?` (sig `kw: (Integer) -> Integer | (Integer, k: Integer) -> Float`) — ref `undefined method 'even?' for Float` @3:19, port silent.
- `3718-7`: `r.kw(1, k: 2).noise` — ref `undefined method 'noise' for Float` @3:17, port silent.
- `3718-8`: `u = opts ? 1 : "s"; r.only(u, **opts).noise` — ref `undefined method 'noise' for :int` @4:21 (v0.5.1 `:int | :str`), port silent.
- `CTRL-1`: `r.two(1).upcase` — ref `undefined method 'upcase' for Integer` @3:12, port silent (fresh-binary re-measure delta: survey source-read expected the port to fire).
Owned by D5 (`Reach` + `Readings`, `KeywordArguments`); safe decline per I8.
The rows are the D5 acceptance set.
