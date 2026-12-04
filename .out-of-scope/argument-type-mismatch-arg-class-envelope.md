# ATM arg-class envelope shapes beyond the ported core

`call.argument-type-mismatch` still declines several argument envelope shapes
the reference decides when a project `sig/` gives the call a parameter contract.
With `sig/widget.rbs` declaring `Widget#take_string: (::String) -> void`,
`#take_int: (::Integer) -> void`, `#take_bool: (bool) -> void`,
`#take_nested: (Widget::Nested) -> void`, and `#take_blk: () { (::String) -> void } -> void`,
the current master probe is:

| probe row | reference | port on master `15e5a1a` |
|---|---|---|
| `w.take_string(JSON::ParserError.new)` | fires, `got JSON::ParserError` | **fires the same tuple** |
| `w.take_string(String)` | fires, `got singleton(String)` | silent |
| `w.take_string(URI::HTTP)` | fires, `got singleton(URI::HTTP)` | silent |
| `w.take_bool(1)` | fires, `expected bool, got 1` | silent |
| `w.take_string(Set.new)` | fires, `got Set[]` | silent |
| `w.take_string(URI.parse("http://example.com"))` | fires, `got URI::FTP \| … \| URI::WSS` | silent |
| `w.take_string(proc { })` | fires, `got Proc` | silent |
| `w.take_string(w.make_object)` (`make_object: () -> Object`) | fires, `got Object` | **fires the same tuple** |
| `w.take_string(w.make_time)` (`make_time: () -> Time`) | fires, `got Time` | silent |
| `w.take_string(w.make_comparable)` (`make_comparable: () -> Comparable`) | fires, `got Comparable` | silent |
| `w.take_string(Pathname.new("x"))` | fires, `got #<Pathname:x>` | silent |
| `w.take_nested("s")` | fires, `expected Widget::Nested` | **fires the same tuple** |
| `w.take_blk { \|x\| w.take_int(x) }` | fires, `expected Integer, got String` | silent |

So part of the original envelope has already closed since the issue was filed:
qualified leaf keys (`JSON::ParserError`), nested parameter names
(`Widget::Nested`), and the sig-return `Object` path now match. The singleton,
bool-param, `Set`/`URI`/proc/`Pathname` argument, other sig-return, and
block-param rows remain coverage losses.

## Why this is out of scope

These are lenient coverage losses, not false positives, and the measure-first
step predicts **zero independently closable corpus gaps**. On master
`15e5a1a` (reference pin `bbea1bac4`), `harness/gap_census.py --sweep` over the
standing eight-corpus set reports 444 reference-only gaps, of which 59 are
`call.argument-type-mismatch`.

None of the explicit envelope shapes this issue tracks appears in those 59
rows:

| shape | standing-sweep ATM rows |
|---|---:|
| `got singleton(…)` class-object arguments | **0** |
| `expected bool` parameters | **0** |
| `got Set…` arguments | **0** |
| `got URI::…` / URI-union arguments | **0** |
| `got Proc` arguments | **0** |
| `got Object` sig-return arguments | **0** |
| `got Time` sig-return arguments | **0** |
| `got Comparable` sig-return arguments | **0** |
| `got #<Pathname…>` arguments | **0** |

The 59 rows are other mechanisms:

- 40 × `String#[]` with a symbol argument in dependabot. The argument/parameter
  channel itself already matches: a direct `result = "x"; result[:success]`
  probe fires identically on both engines. The corpus gap is in how the
  receiver `result = run_command(…)` is typed, not in the argument envelope.
- 8 × `Bundler::LockfileParser.new(lockfile)`, where the reference judges a
  `Dynamic[top] | String | nil` method-return/ivar join. This is the joined
  argument family tracked by #396, not one of this issue's concrete arg-class
  shapes.
- 4 × `Array#[]` inside `CSV.parse … do |row|` in concurrent-ruby. These need
  the entered block's `row` binding before the call can even resolve. That is
  the entered-block-parameter mechanism of absorbed flow issues #315/#190
  (F1f), not an independent dispatch slice; the direct control
  `row = []; row["x"]` already fires identically on both engines.
- The remaining seven rows are receiver-resolution, nilable/narrowing,
  generic-element, or shape-typing families: `select(1)` on a model class,
  `Base64.urlsafe_decode64(encoded_state)` (`Dynamic[top]?`),
  `StringIO.new(text)` (`Dynamic[top]?`), `CGI.parse(redis_uri.query)`
  (`String?`), `Shellwords.join(command)` (`non-empty-array[top]`),
  `Time.iso8601(timestamp)` behind `timestamp.is_a?(String)`, and
  `UNIXSocket.new(local_socket_path)` (`String?`).

A direct block-param *argument* row (`w.take_blk { |x| w.take_int(x) }`) is
still reproducible, but no standing-sweep ATM row has that shape. The only
block-param-adjacent sweep rows are the four receiver rows above, and the
general binding mechanism is already absorbed into the flow cluster. Building
it here would duplicate F1f and touch the flow/scope machinery this issue is
not meant to own.

The remaining non-block rows would each be real inference or acceptance work —
class-object acceptance, `bool`/proc/singleton parameter heads, sig-return
propagation for module and core types, value-pinned `Pathname.new`, and unioned
`URI.parse` returns — but the standing measurement gives each a corpus prize of
zero. Under the measure-first rule, that is not enough reason to take the new
false-positive surface.

## What would change the decision

A future standing-sweep row whose reference message or reduced probe is one of
these exact shapes, with the block-param rows judged only after F1f's entered
block binding lands:

- a class object passed as an argument (`got singleton(String)`,
  `got singleton(URI::HTTP)`, …);
- a `bool` parameter rejecting a non-bool argument;
- a concrete `Set`, `Proc`, `Time`, `Comparable`, `Pathname`, or URI-union
  argument reaching the ATM parameter gate;
- a project-sig return of one of those types feeding an argument position.

When such a row exists, build one shape per slice as the issue brief says:
singleton arguments first, then the non-block sig-return/constructor shapes;
leave entered-block parameter binding to the flow cluster unless F1f explicitly
declines it. Re-probe the qualified-name, nested-name and `Object` rows as
must-still-fire controls.

## Prior requests

- #395: "Coverage: argument-type-mismatch arg-class envelope gaps (qualified
  names, singletons, bool, sig-return)"
