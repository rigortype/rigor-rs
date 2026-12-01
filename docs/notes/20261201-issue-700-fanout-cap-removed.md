# #700 — the #436 reaching-write fan-out cap is removed (PR #1099)

Landed as `ff02c29e` on 2026-12-01. The cap (`MAX_REACHING_WRITES = 256`)
was a port-local backward-walk budget from #436. #441's absorption guard made
it unnecessary on the measured real files, while keeping it cost oracle parity:
the reference still answers joins past 256 writes, and the cap's skipped walk
was visible to folding and dead-arm narrowing.

## Decision

Remove the cap rather than retune it. The absorption guard is exact where it
fires: `Reach::UNKNOWN` is `Reach::join`'s top element and `Some(None)` is
`pin_join`'s, so no later write can change the saturated tuple. It is not a
complexity theorem — precise-only joins need not saturate — but the measured
precise-only residual bands cost the same with and without the cap, so the cap
was not protecting them. The design companion's root-cause note stands: the
durable fix for the whole backward-walk family is F1's forward threaded-scope
evaluator, not another write-count budget.

## Measured outcome

Parity probes (full tuples) on master `39f9a6f8` vs head `31384a3e`:

- `fan255` (256 writes) fired on reference, master and head — the
  must-still-fire control.
- `fan256` (257 writes) fired on the reference, was silent on master, and fired
  on the head. The same held at 512 extra writes in review.
- #441 `x4`/`x6` were unchanged.
- #442's residual message-drift row moved from same-key `zz for Float` on
  master to the reference's exact `zz for 1.5` tuple on the head.
- Standing sweep port-vs-port full tuples: 0 additions, 0 retractions in every
  corpus. Installed gem tree (1,518 files): 42 diagnostics on both sides, 0
  additions, 0 retractions.
- `fp_audit --gaps --sweep`: 0 FP; gaps unchanged at 427 total (202
  `call.undefined-method`, 138 `call.possible-nil-receiver`, 59
  `call.argument-type-mismatch`, 18 `flow.always-truthy-condition`, 8
  `call.wrong-arity`, 2 `flow.dead-assignment`).

Release timings, sequential medians except the high-W scaling rows:

| input | capped master | uncapped head |
|---|---:|---:|
| parser `lexer-F0.rb` / `lexer-F1.rb` | 1.644 / 1.993 s | 1.654 / 2.142 s |
| rdoc `markdown.rb` | 2.713 s | 2.652 s |
| regexp_parser `scanner.rb` | 0.223 s | 0.222 s |
| installed gem tree, 1,518 files | 24.155 s | 24.528 s |
| `onevar` W=512 / 1024 / 2048 / 4096 | 0.184 / 0.176 / 0.243 / 0.471 s | 0.189 / 0.287 / 0.606 / 1.777 s |

The high-W uncapped row still grows faster than the capped decline, but it is
far from the pre-#441 minutes-scale W^4 band and remains faster than the oracle
at W=4096 (1.777 s vs 2.241 s). The precise-only generated families stayed
superlinear on both binaries at essentially the same times (for example the
chain-in-loop W=1536 row was 13.954 s capped and 13.045 s uncapped).

`RIGOR_REACH_MEMO_AUDIT=1` is a debug-mode casualty: lexer-F1 went from 2.514 s
capped to over 70 s uncapped, while lexer-F0 already exceeded 70 s on both.
Audit recomputes every memo hit without keeping the memo's asymptotic benefit,
so this is not a user-facing regression; targeted audit rows (`fan256`, `x6`,
#442 drift, `onevar_512`) were clean, as were the reviewer's audit rows.

## Review and follow-ups

Claude Opus high approved the feature-complete head after re-probing the rows
and 25 additional counterexample families; nothing fired where master and the
reference were both silent. The design companion (a Devin substitute after
Fable/Grok provider failures) returned `Design verdict: sound`.

Adjacent pre-existing F1 matters were recorded on epic #1074 rather than filed
as new issues, per the cluster rules:

- block write-back coverage: reference fires `zz for 2` inside a `times` block
  shape where the port is silent;
- high-fanout direct-local precision gaps (`v.zz` and alternating-literal
  unions) where the reference fires and the port stays silent;
- a top-level union-literal equality FP: `v = 0; v = 1 if rand > 0.5; if v ==
  1000; v.zz; end` fires `zz for 0 | 1` on the port where the reference only
  flags the falsey condition. This reproduces on master with one extra write
  and is not caused by the cap removal.

The test-prose nit from review (dead-write/guard controls still using count/cap
language) was left unfixed on the approved SHA; it is a comment-only cleanup
for a later touch of the same test.
