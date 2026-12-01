# Per-element fold shapes beyond a bare `|x|` literal block over a Tuple

rigor-rs ports the reference's per-element block fold
(`try_per_element_block_fold`, `expression_typer.rb`) for one shape: a Tuple
receiver, a literal block, and a single positional parameter. The reference
folds four more shapes that the port declines:

```ruby
["a", "b"].map(&:to_s).frob        # reference: … for ["a", "b"]   port: … for Array
(1..3).map { |x| x + 1 }.frob      # reference: … for [2, 3, 4]    port: silent
[1, 2].map { |(a, b)| a }.frob     # reference: … for [1, 2]       port: … for Array
[1, 2].map { |x, y| x }.frob       # reference: … for [1, 2]       port: … for Array
```

These are the `&:sym` shorthand (`per_element_symbol_results`), a
`Constant<Range>` receiver (`constant_range_elements`, at most 8 elements), a
destructured parameter, and extra positional parameters
(`BlockParameterBinder`'s yield-time spread).

## Why this is out of scope

Each decline is on the safe side. Three of the four rows already fire the same
`(rule, line, column)` as the reference: only the message names a wider
receiver, so they are not gaps. The range row is silent because the port has
no `Range` carrier for a range literal. That carrier is
`range-literal-receiver-witnessing.md`'s decision.

A fold only matters to the gates when a later diagnostic depends on the
folded type. The gap census at the `bbea1bac4` pin (master `ca9bca6f`, 427
gaps over the standing sweep) has none that these shapes explain:

- 10 gap rows have `(&:` within four lines of them. Every one calls a
  method the loaded RBS lacks (`index_by`, `presence`, `YAML.load_stream`, …)
  on a receiver that is not a finite collection.
- 9 have a multi-name block parameter list nearby. None is a per-element
  fold receiver: they are `Hash#each` pairs, `each_with_index` chains, a
  `merge!` block, or an unrelated heredoc.
- None comes from a range literal.

AGENTS.md does not build a coverage slice without a gap count that predicts
it closes something. This one predicts none.

The fifth row of #293 was different. `[1, 2].map(2) { |x| x }.frob` was a
false positive: the reference types a block call that no overload admits
by arity as `Dynamic[top]` (`block_call_fallback`). That one is fixed. See
`harness/corpus/185_block_call_arity_fallback.rb`.

## What would change the decision

A sweep gap whose receiver is a folded per-element result: a downstream
diagnostic on `[...]` built from a `&:sym`, range, or multi-parameter block.
Building the multi-parameter shapes means porting `BlockParameterBinder`'s
per-element spread, not binding `expected[0]` flat. A flat bind pins
destructured names wrongly, and that is an FP vector.

## Prior requests

- #293: "Finite-collection fold coverage: &:sym shorthand, range literals,
  destructured/extra params"
