# Block-bearing `call.wrong-arity` / ATM envelopes

rigor-rs declines `call.wrong-arity` on a call carrying a literal block or a
named block-pass, and declines `call.argument-type-mismatch` whenever a call
carries a block-pass. The reference cannot see the block in Prism's positional
`arguments()` list, so it still applies its collapsed checks:

```ruby
[1, 2].first(1, 2) { |z| z }          # reference: wrong-arity   port: silent
b = proc {}
[1, 2].first(1, 2, &b)                # reference: wrong-arity   port: silent
b = proc { |i| i }
[1, 2, 3].fetch("x", &b)              # reference: ATM           port: silent
```

The anonymous block-pass `&` already matches for wrong-arity: both engines fire
on `def m(&) = [1, 2].first(1, 2, &)`. The nearby plain-call controls also match:
`[1, 2].first(1, 2)` fires the same wrong-arity tuple on both engines, and
`[1, 2, 3].fetch("x")` fires the same ATM tuple on both.

## Why this is out of scope

This is a lenient coverage gap, not a false positive, and the measure-first step
predicts **zero corpus gaps closed**. On master `7451fb4` (reference pin
`bbea1bac4`), `harness/gap_census.py --sweep` over the standing eight-corpus set
reports 444 reference-only gaps. Relevant totals:

| rule | sweep gaps | gaps whose emitting call carries a literal block or `&` block-pass |
|---|---:|---:|
| `call.wrong-arity` | 8 | **0** |
| `call.argument-type-mismatch` | 59 | **0** |

The classification parsed every emitting corpus file with Prism and inspected
the `CallNode` at each gap's line and method. All 67 rows were plain calls: no
`BlockNode` and no `BlockArgumentNode`. The eight wrong-arity rows are
`Redis.new` ×2, `Socket.getnameinfo` ×2, `IO.popen`, `Errno::ECONNRESET.new`,
`Concurrent::Channel.go_via` and `Concurrent::Channel.go_loop_via`; none carries
a block. The ATM rows are dominated by `String#[]` ×40 and
`Bundler::LockfileParser.new` ×8; none carries a block or block-pass either.

The hand-built fixture does contain one expected-missing row
(`harness/corpus/116_splat_arg_arity.rb:52`, a named `&b`). One synthetic row is
not a measured corpus prize. Building the change means deciding when the
reference's collapsed min/max envelope is still valid across overloads whose
block forms can have different positional contracts, and widening ATM's
plain-call gate across `&b`, `&:sym` and `&nil`. Each is a new false-positive
surface in ordinary code, taken here for zero measured rows.

## What would change the decision

A future standing-sweep corpus row in this exact shape: a reference-only
`call.wrong-arity` or `call.argument-type-mismatch` whose emitting call carries
a literal block, `&name`, `&:symbol`, or anonymous `&`. With that count in hand,
split the two halves as #176 describes: wrong-arity first only for overload sets
whose block and non-block forms share the collapsed positional envelope, then
ATM for block-pass shapes after probing `&:sym`, anonymous `&` and `&nil`.
Re-probe the fixture row when either half lands.

## Prior requests

- #176: "Block-bearing calls: reference fires its collapsed arity envelope and
  ATM on block-pass where the port defers"
