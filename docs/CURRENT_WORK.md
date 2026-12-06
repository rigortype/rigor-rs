# rigor-rs — Current Work

The baton: **what is in flight and what to pull next**. This file is NOT a
running log — landed arcs, per-issue outcomes and follow-ups live in
GitHub issues/PRs, `docs/notes/` and `docs/adr/`; history: `git log`.
Keep only non-obvious in-flight matters that cross issue boundaries;
prune entries that are done or already captured elsewhere.
Port map: [PORT_BACKLOG.md](PORT_BACKLOG.md). Hard byte budget
(`harness/docs_check.py`).


## Now / Next

▶ Flow work runs through the #1074 slice sequence (ADR-0047, #1069); S11a
landed the indexed-narrowing side table (switch OFF), S11b+ continue the
side tables. Do not pull F1a/F1g issues piecemeal — the epic names the
slices.
- **Flow-env residuals to route, not patch piecemeal**: #1071 decided
  short-circuit exits, #1072 begin-checkpoint memory (perf, S15
  re-measures), #1014 rescue-arm block writes (S12).
- **S2b landed DARK** (#1140, `EXITS_SWITCH_DEFAULT = false`): the
  class_narrowing / guard_suppression / dead exit sites and class_narrowing's
  `BeginRescue` arm have two paths; an edit there must keep
  `s2b_if_join_arm_drops_follow_the_reference` green in both switch states.
  Turning it on waits on #1078 (chain mention kill + fix-confirmation).
  The legacy `class_narrowing` / `dead` exit predicates and flag off-path
  still need deletion after that re-enable: S2c #1079 is closed, but its
  landed independent subset did not delete them.
- **S11a landed switch-OFF** (#1196, `INDEXED_NARROWING_SWITCH_DEFAULT =
  false`): the table/producer/splice are in place and unit-pinned; flipping
  the flag on waits on three disciplines the splice must own — the poison's
  record-awareness (#366 outer records), the S12 (#1154) closure write-back
  (#388), the retry-edge/break-arg rebinds (#393). Flag-on evidence:
  +5 all-match issues (#406 #507 #511 #595 #596), #1032 0/3→2/3
  ([note](notes/20261206-s11a-indexed-narrowing-switch-off.md)).
- **Pin `v0.4.8`**. Both exception tables EMPTY — new entries are real findings (`UPSTREAM.md`; overlay/`sig/shims` trap).

State (2026-11-22, `v0.4.8`): **174 fixtures / 0 unregistered**; sweep
**0 FP / 437**; effects gate 0 OVER. Clippy `-D warnings`, fresh
`CARGO_TARGET_DIR`.

## Standing conclusions (do not re-litigate without new evidence)
- **Possible-nil / Tier B/C CLOSED, not deferred** — the closing slice deletes
  the concrete-arm FP-safety mechanism; `fp_audit` 0 FP
  ([tier-bc](notes/20260717-tier-bc-track-closed.md)). SCOPE: 85 `Dynamic`-arm
  rows, not the 93 concrete-arm.
- **Reference-FP undefined-method clusters, CLOSED** — `pre_eval:` cross-file
  monkey-patch (inverts the ADR-0033 provenance gate), `nil` receiver,
  rdoc `Hash` ([141](notes/20260807-gap-adjudication-141.md)).
  `v0.3.8` re-adjudication: **395/799 decided** ([799](notes/20260909-gap-adjudication-799.md)).
- **5 FP-safe flow slices closed 0 gaps** — none without an `fp_audit
  --gaps` prediction ([flow-frontier](notes/20260706-flow-frontier-exhausted.md)).
- **Receiver-typing lever open**: gap census buckets by mechanism
  ([census](notes/20260807-gap-census.md)); 4 slices closed **47 rows**.
- **Effects transitive-label lane DECLINED — not parity-portable** (s4): best 5 OVER; parity outranks. [probe](notes/20260826-effects-s4-probe.md).
- **sig-gen closed** — byte surface 0, `--write` sound.
- **Plugin work:** pure-RBS closed [note](notes/20260710-pure-rbs-bundle-track-closed.md);
  sidecar+perf retired [ADR-0037](adr/0037-sidecar-perf-slices-retired-by-measurement.md).

## Build & gates

Tiers + commands: `AGENTS.md` → Gates.

Oracle: `reference/rigor` pin (`UPSTREAM.md`, fresh cwd); sweep
`sweep-corpora.yml`; RBS vendored (ADR-0007; `RIGOR_RBS_CORE_DIR`).
