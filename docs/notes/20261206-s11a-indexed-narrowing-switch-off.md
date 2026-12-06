# S11a — the indexed narrowing side table landed with its switch off (#1149, PR #1196)

Landed as `068fc396` (merge `bd5db51c`) on 2026-12-06. Slice S11a of
epic #1074, `Kind: switch`, `review:full` — two rounds, both `Approved`
(pi `xai/grok-4.6`; round 1 on `84457fd9`, round 2 on the rebased head).

## What is in place behind `INDEXED_NARROWING_SWITCH_DEFAULT = false`

- `Scope`'s indexed side table (`scope.rs`): `IndexedKey`, `indexed_narrowing`,
  `with(out)_indexed_narrowing`, flat-env transport; the join is the field's
  pre-existing `join_bindings` presence-intersection-with-union.
- The evaluator producer: `eval_index_or_write`'s record half
  (statement_evaluator.rb:1776) — minted pre-widening, gated on
  `stable_key`, `fully_tracked_receiver_type?`, `verbatim_slot?` and the
  lowering's `operand` flag; inserted after the unmodeled-carrier poison.
- `invalidate_after_call`'s element half (`widen_mutated_slot`): memberwise
  widen in evaluated positions, `string_slot_floor`, drop on decline — and
  never served from an ITERATED position (`while`/`until`/`for` body,
  `Kernel#loop` block), the oracle-verified equivalence pinned by
  `iterated_depth`.
- The `check_env_at` splice and `Scope#type_env` materialization, both
  flag-gated. Five unit tests pin the table's join/rebind, the mint split
  and the mutator split.

## Measured outcome

**Flag-on** (head `998ace1d`): cluster run 46 all-match vs master 41
(+all-match #406 #507 #511 #595 #596; #1032 0/3→2/3; zero per-issue
regressions after porting the element-mutator invalidation — which the
per-issue diff caught regressing #407 first). Timing on `gitlab-foss/lib`:
-0.8% best / +0.7% median. fp_audit standing set: 0 FP.

**Flag-off** (landing head): zero diagnostic diff vs master by
construction AND measured — cluster 41/107 (the +1 diverging issue vs
master's 106 is the epic's own #1074 finding-row group), every issue at
its master count; the ten oracle-verified `rigor-cli` rows that were red
flag-on are green.

## Why the flag is off — three disciplines the splice needs before it can own the records

1. **The unmodeled-carrier poison over-drops.** `unstable_receiver_roots_in`
   / `captured_writes` rebind their root, and a rebind drops records. The
   reference KEEPS the outer record across a block-body attribute write
   (`[1].each { h.default ||= 0 }`, rigor-rs#366's post-block read) and
   across typed-operand / case-guard writes. The poison was calibrated for
   bindings, where only the block's own scope read them.
2. **The closure write-back rebind** (rigor-rs#388): a block-body INDEX
   write (`[1].each { h[:a] ||= "t" }`) drops the outer record in the
   reference; the evaluator does not enter the block (S12 #1154).
3. **The retry-edge rebind** (rigor-rs#393, `eval_retried_begin`) and a
   break-argument's joined mutation drop records the evaluator's walk
   still carries.

## Findings recorded on the epic (rows under `harness/clusters/flow/`)

- `1074-1` ivar indexed `||=` read path — port's flat `[]` readers are
  local-only.
- `1074-2` loop-carried binding after an element-mutated root.
- `1074-3` (review R1) Kernel#loop interior keeps its own record;
  `recovery_iterative` lowers `operand: false`.
- `1074-4` (review R2) method/class/module-body indexed `||=` keeps its
  record in the reference.
- Pre-existing, unchanged: `1032-3` (rescue-modifier VALUE union), `313-5`
  (`op=` stored-type dispatch), #596's stale record.

## Next

The flag flips on in the slice that ports the three disciplines above —
the closure write-back half is S12 (#1154)'s, the poison's
record-awareness and the retry/break rebinds fit S11c (#1151)/S11e
(#1153)'s side-table work. Flag-on evidence says the flip is worth
+5 all-match issues and #1032 0/3→2/3 once they land.
