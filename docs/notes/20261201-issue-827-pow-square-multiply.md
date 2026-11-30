# #827 — bit-limit fold perf: power spellers on square-and-multiply (PR #1086)

Merged `ce1c2f7` (review:neutral, grok-4.6 Approved on `6da63b5b`).

## What landed

`decimal_pow` (i64 bases) spelled exact powers by digit-vector long
multiplication in base 10 — O(exponent) iterations over a growing digit
vector, two u128 divisions per digit — and `chunks_pow` (BigInt bases)
iterated multiplication in base-1e9 chunks. Both now share
`chunks_pow_capped` (`crates/rigor-infer/src/folding.rs`): MSB-first
square-and-multiply in base-1e9 chunks, capping at the 457-word boundary
`chunks_pow` already used.

The cap-soundness argument the review verified: MSB-first scanning makes
every intermediate a prefix power `base^q` with `q <= e`, so intermediates
never exceed the final magnitude (LSB-first would NOT be safe — `base^(2^k)`
can exceed `base^e`); a capped intermediate therefore proves the final
oversized under either sign's `decimal_oversized` gate. Exact-needed results
(bit length ≤ 13606, including the strict negative-gate boundary
`mag == 2^13606`) never exceed 456 words, so the cap never trips where the
gate reads exactly. Cap substitution is always the positive `2^13607`
spelling, oversized under both the `>=` (positive) and `>` (negative) gates.

## Measured (release, aarch64)

| input | master | PR | |
|---|---|---|---|
| 2,100-line fold-heavy file (the #827 repro) | 172.8 s | 1.8 s | ~97× |
| `x = 2 ** 13606` ×100 | 17.80 s | 0.17 s | ~105× |
| `x = 3 ** -8585` ×100 | 11.17 s | 0.17 s | ~66× |
| `x = 7 ** 4000` ×100 | 4.37 s | 0.16 s | ~27× |
| `x = 1 ** -99999999999` | iterated 1e11 digit-steps | 0.16 s | hole closed |
| mastodon/app (1,293 files, best-of-3) | 0.83 s | 0.80 s | no regression |

Pre-fix sample profile: `decimal_pow` was 5,876/5,879 on-stack samples.

## Parity evidence

mastodon/app master-vs-branch byte-identical diagnostics; run.rb 0 FP /
coverage unchanged; 30+ oracle probe rows all match — multi-thousand-digit
literal spellings byte-identical, incl. the reviewer's knife-edges:
`(-4) ** 6803` (exact `-2^13606`, negative-gate boundary) vs `4 ** 6803`
(widened), `3 ** 13606` (cap backstop under a precheck undercount),
`9 ** 4261/4262`, and the `e == 0` rows.

## Follow-ups (recorded, not blocking)

- The `(±1) ** -n` / `0 ** -n` rows (`1 ** -99999999999` ref `for 1`,
  `0 ** -5` ref `for Numeric`, port silent) are the declined-call typing gap
  disclosed in PR #823 — pre-existing, now probeable because the digit loop
  no longer hangs. Coverage, not an FP.
- `chunks_pow_capped`'s "e is bounded …" comment is true of the widening
  decision, not the result size (`3 ** 13606` is the witness) — comment
  nuance the reviewer noted.
- #860 (giant Bignum literal pinning, ~8µs/digit) is the adjacent residual
  in the same file family — the `<4001-digit> << 280` repro line was ~2ms
  and untouched by this PR; the pow paths no longer mask it.
