# #130 bounded ranges, slice 2 (ADR-109 stages 2/3)

Branch `t3/issue-130-bounded-ranges-2`, cut from `origin/master` `af96dd9f`
(reference pin `d4a04a50`, v0.4.9).

## Probed scope (master `af96dd9f`, release, fresh cwd, `--no-cache`)

Re-probed with `harness/probe.py -e`, 3 identical runs per row:

- **Value-pinned receivers** — `5.clamp(1, 9).frobnicate` and
  `5.clamp(1..9).frobnicate` fire on the reference for `5`; `(5 + 3).clamp(1, 9)`
  for `8`; `5.clamp(1, 9).digits.frobnicate` for `[5]`; `5.clamp(6, 9)` for
  `6`; `5.0.clamp(1.0, 9.0)` for `5.0`; `5.clamp(1, 9.0)` / `5.clamp(nil, 9)`
  for `5`; `5.clamp(9, 1)` for `1 | 9 | Integer`; `5.clamp(1...9)` /
  `5.clamp(9..1)` for `Integer`. Port silent on all (folding.rs has no
  `clamp` scalar fold, and the clamp arm only handles a bare nominal).
- **Chained clamps** — `Integer.sqrt(50).clamp(1, 9).clamp(2, 5)` and pinned
  local / range variants fire for `Integer[2..5]`; `n.clamp(1..9)` on a
  `rand(1..6)` receiver stays `Integer[1..6]`; reversed / empty intersections
  answer the RBS union (`1 | 9 | Integer`, `10 | 20 | Integer`) or `Integer`.
  Port silent (no clamp on `Type::IntegerRange`).
- **Float range carriers / Float clamp brackets** — `rand(1.0..2.0)`,
  `rand(1.0...2.0)`, `rand(0.0...1.0)`, `rand(1..2.0)`, `rand(1.0..2)`,
  `Random.rand(1.0..2.0)`, `f.clamp(1.0, 2.0)`, `f.clamp(1.0..2.0)` and
  `FloatRange#clamp` fire for `Float[1.0..2.0]` / `Float[0.0...1.0]` etc.
  The join control (`j = rand(1.0..2.0); j = 3.0 if c; j.frobnicate`) is
  silent on both. Port silent: it has no `FloatRange` carrier (a bare `Float`
  would collapse the join and fire).
- **`Random.new.rand(...)`** — `Random.new.rand(1.0..2.0)` -> `Float`,
  `.rand(1..6)` / `.rand(5)` -> `Integer`, `.rand(0.0...1.0)` / `.rand(1.0)` /
  `.rand` -> `Float` fire on the reference; port silent (the flat RBS return
  slot collapses the divergent `Random#rand` overloads, though
  `select_instance_overloads_for_call` already selects them with arg shapes).
- **Union dispatch shapes** — `ENV.fetch('X', 30).to_i.clamp(0, 60).seconds`,
  `x = c ? Integer.sqrt(5) : 5; x.clamp(1, 9)` and `x = c ? "12" : 3; x.to_i`
  fire on the reference, port silent. Deferred: receiver is a union the port
  does not dispatch through (`Dynamic`).
- **Comparison narrowing** — `x = rand(1..6); if x.zero?; x.zz; end` and
  `v = Integer.sqrt(50).clamp(0, 100); if v < 0; v.frobnicate; end` are silent
  upstream and fire on master (pre-existing narrowing gaps, deferred);
  `f = rand; if f > 0.0; f.frobnicate` already fires at the same key on both.
- **F1 guard shape** — `return unless n.is_a?(Integer); n.clamp(1, 9)` still
  depends on #1074; deferred.

## Prediction

The standing-set gap census has no bounded-range row (prior slices measured
0 gaps); expect **0 standing-set gaps closed** and 0 FP, with the new rows
pinned in a synthetic fixture.

## Landed

- `folding::fold_clamp`: value-pinned `Integer` / `Float` receiver clamp
  (`5.clamp(1, 9)`, `5.clamp(1..9)`, mixed/nil bounds, constant folding to the
  clamped value); exclusive/reversed/NaN brackets decline to the RBS fallback.
- `range_fold`: `IntegerRange` and `FloatRange` receiver clamp intersection
  (pair and range brackets), the `FloatRange` carrier for `rand(a..b)` /
  `clamp(a..b)` / `clamp(a, b)` / `FloatRange#clamp`, and the RBS
  `self | A | B` / `self | A` fallback shapes for declined brackets.
- `Random#rand` instance dispatch selects the Integer/Float overload from the
  argument class or literal Range endpoints.
- `Type::FloatRange(FloatRangeScalar)` in `rigor-types` with reference
  `Float[...]` display, erasure to `Float`, and the scalar/flow/mutation arms.
- Fixture `harness/corpus/209_bounded_ranges_stage2.rb` pins 66 shared firing
  rows, silent controls, and 4 recorded reference-only gaps (F1 guard, union
  dispatch). Existing fixture 186/189 gaps in the covered families now match.

Measured outcome: `gap_census.py --sweep` **0 gaps closed** (741 before and
after, identical dump), **0 FP**; clippy 1.88 clean.

Deferred (measured, stay gaps / pre-existing FP): union receiver dispatch
(`ENV.fetch(...).to_i.clamp(...)`, `Integer | Constant`, `String | Integer`
`to_i`), F1 `is_a?` guard shapes (#1074), Float/Integer comparison narrowing
and dead-branch suppression on bounded carriers (port fires inside `x.zero?` /
`v < 0` branches where the reference is silent).
