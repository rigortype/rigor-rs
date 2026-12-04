# Attributing an op-assigned meta-new factory block to its constant

rigor-rs does not file the `def`s of a `Const ||= Class.new { … }` factory
block under `Const`. The reference does: upstream #963 treats the two
or-write spellings (`Const ||= …` and `Holder::Const ||= …`) as the
define-once form of the plain write, because evaluating the rvalue names the
class after the constant. The plain write and the long spelling
`Const = Const || …` are already ported; `&&=` is not a naming write on the
reference either.

```ruby
K3 ||= Class.new { def k3_d = 1 }
k3_d   # reference: call.unresolved-toplevel@2:1   port: silent
```

The same divergence reproduces for `Module.new`, `Struct.new` and
`Data.define`, for a rooted or qualified target (`::K3`, `M::K3`), and with a
`.freeze` tail. In each case the reference files the block's
`def` on the written constant, so it is not a toplevel method and the later
bare call fires. The port lowers a constant or-write through the unmodeled
write recovery path, so the factory block reads as anonymous and its `def`
keeps the toplevel leniency.

## Why this is out of scope

This is a coverage loss, never a false positive: the port is silent where the
oracle fires. Measured on master `d94c512f` at pin `bbea1bac4` (2026-12-04),
`python3 harness/gap_census.py --sweep` found 444 reference-only rows over
the standing eight-corpus set. **Zero** were `call.unresolved-toplevel`, so
this mechanism explains **0** of them.

The zero is not an artefact of the rule histogram alone. An AST scan of the
same corpora (9,036 `.rb` files) found only five bare constant `||=` writes
in total and **no** bare or qualified constant `||=` / `&&=` write whose
direct rvalue was one of the four factory calls. The shape the slice would
cover does not occur in the measured corpus set.

The probe itself is real, not a harness mismatch. On master `d94c512f`:

```text
K3 ||= Class.new { def k3_d = 1 }; k3_d      ref fires @2:1 / port silent
M3 ||= Module.new { def m3_d = 1 }; m3_d     ref fires @2:1 / port silent
K3 = Class.new { def k3_d = 1 }; k3_d        both fire @2:1
K3 = K3 || Class.new { def k3_d = 1 }; k3_d  both fire @2:1
K3 &&= Class.new { def k3_d = 1 }; k3_d      both silent
```

AGENTS.md does not build a coverage slice without an `fp_audit --gaps` count
predicting that it closes gaps. This one predicts none. Building it is also
not a narrow attribution patch: the lowered arena has no owned constant
or-write node today, so the write target and conditional-write semantics
would have to be modelled or otherwise threaded into the def-attribution
walk without disturbing flow writes.

## What would change the decision

A standing-sweep corpus whose gap census contains a
`call.unresolved-toplevel` row explained by this shape, or real corpus use of
a constant `||=` factory block at all. Re-measure at the then-current pin and
re-open with the count. If constant or-writes gain an owned lowering for
another reason, re-probe this row first: the attribution slice may then be
cheap enough to reconsider even before a corpus row appears.

## Prior requests

- #189: "infer: K3 ||= Class.new { def m } coverage gap"
