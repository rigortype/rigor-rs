# Port invariants I1–I3: write-stamped facts, one content floor, one certainty gate

Status: proposed 2027-01-01 (v0.5.1 Phase 3 pin PR, issue
[#1514](https://github.com/rigortype/rigor-rs/issues/1514)).

## Context

The `v0.4.9 → v0.5.1` range rewrote three inference rules that the port had
previously approximated:

- **ADR-135** — a content fact about a mutable object needs positive proof, and
  anything unrecognised floors it.
- **ADR-139** — a control-flow edge is computed from its source scopes over
  every `Scope` field, and a binding survives a raise edge only by object
  identity.
- **ADR-101 (amended)** — the optimistic mark propagates fail-closed, and one
  certainty gate reads it.

The port had to adopt each rule to retract the `v0.5.1` false positives without
over-declining the typing readers. The three invariants below are hard to
reverse because they change `Scope`'s value identity, every content-carrying
binding, and the single place truthiness may be read.

## Decision

### I1 — A binding is identified by its write, not by its type

Every transition that upstream performs through `with_local`, `with_ivar`,
`with_cvar`, `with_global`, `with_indexed_narrowing` and
`with_method_chain_narrowing` stamps the entry with a fresh `WriteStamp`,
including a narrowing that leaves the type equal. Edges compare stamps, not
`TypeId` equality. Where upstream shares one object (`Constant[nil]`), the port
may floor more; that is a coverage loss and is recorded as one.

Measured: the four identity probes of the migration survey's `ident.out`
(`x = 1; begin; x = 1; ...` silent, `x = nil; ... x = nil; ...` reports `nil`,
a narrowing rebinds, an untouched binding reports) are held by the Scope raise
edge tests; the rescue-edge fixtures retract 183:138 and 200:80.

### I2 — Unknown is escape

A content fact (tuple arity and slots, hash-shape values, a String literal's
value, an emptiness witness, a pinned element) survives a use only on a closed
borrow list. The classifier's last arm floors. There is one floor function; a
property test holds it idempotent, wider than its input, and
presence-preserving on kept keys. The mutator, reader and self-returner lists
are projections of the vendored `object_effects.yml`, not hand lists.

Measured: the mutable-value floor retracted the `v0.5.1` fixture rows in 122,
141, 150, 160, 165, 73 and 184; the argument hand-off floor retracted 150:145,
and `super(o)` / `yield g` / `eval` floors retracted 150:145, 194:38, 200:40
and 200:80.

### I3 — Certainty has one gate, and the two kinds of reader differ

A reporting reader declines on any doubt (`:any_doubt`), and may decline more
than upstream. A typing reader declines exactly where upstream does
(`:carrier`); it is ported by rule with upstream's optimistic-doubt matrix rows
as fixtures. No code outside the gate reads the truthiness of a type.

Measured: the optimistic resolver is total (an expression is as doubtful as
anything evaluated inside it), and `CertaintyGate` is the only caller of
`Narrowing.predicate_certainty`; the dead-arm and narrowing-edge cases stay
inside the gate. The class-mixed mark and its discharges follow the same
fail-closed posture.

### Other invariants as they apply to this pin

- **I8** — a decline is judged per consumer; the inline-RBS decline and the
  effects direct lane are coverage losses, never false positives.
- **I10** — nothing is ported that has no caller at the pin (`OverloadReach`,
  `ParamOverlap`, surface-write read rules, and run-point kinds are not wired).
- **I12** — ritual checks ask the pinned reference; `vendor_effects.py` now
  resolves `projections.yml` and the new `chain_read_tables.rs` from the
  reference's own reader and catalogue through Ruby 4.0.5, never by parsing
  Ruby source.
- **I15** — effects are a sound subset in `check`; `harness/effects_diff.py`
  runs at the pin head with zero OVER.
- **I16** — the class-mixed mark lands with its discharges; no user-method
  coverage drop beyond the reference's own.

## Supersession

This ADR supersedes [ADR-0035](0035-inline-rbs-deferred.md). Reason 1 of
ADR-0035 — "inline RBS is opt-in in the reference" — no longer holds at the
`v0.5.1` pin: from `v0.5.0` the built-in `rbs` ≥ 4.1 parser makes the inline
reader default-on regardless of the host gem. Reasons 2 and 3 stand (no
Ruby-free parser at the vendored rbs 4.0.2 grammar, and no source-derived
plugin surface). The port therefore keeps the N9 decline as the current safe
posture: every inline-annotated member reads `Dynamic`, so the family is
coverage gaps, never false positives, until the reader lands with an rbs parser
upgrade (N9).

## Consequences

- The write-stamp and floor machinery is the shared substrate for Phase 4
  coverage (exited-arm `nil`, dead operand sides, literal `send` targets,
  `include HELPER`, splat of an array literal, interface arguments, regex group
  statuses).
- The `v0.5.1` snapshot re-baseline keeps the message drifts at the same
  `(rule, line, col)` key and retracts the 23 rows listed in the pin note.
- Inline-annotated fixtures remain explicit coverage gaps until N9.
