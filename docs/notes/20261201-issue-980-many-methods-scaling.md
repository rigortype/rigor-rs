# #980 — per-file scans indexed for many-small-methods files (PR #1100)

Landed as `10640fb2` on 2026-12-01. A file with thousands of small methods hit
several O(sites × nodes) scans. Each re-walked the whole arena per query:
lexical-self resolution, block containment, file-local literal-def lookup,
rescue retry and `===` checks, class-narrowing coarse locals, `raise`
redefinition lookup, dead-assignment collection, and (under a leading
`def raise(*); end`) the callee-floor read-only scan.

## Mechanism

`ReachIndex` precomputes the span and name tables once per file. The scans'
exact predicates stay at the query sites, and exact duplicate scope spans fall
back to the legacy stable scan where arena-order ties are observable. The
callee-floor skip is exact: `readonly_positions` only inserts a position
whose argument is a `LocalVariableRead`, so with no bare-local argument its
set is empty.

## Measured outcome

Release timings on `harness/time_many_methods.py`'s shape (master / head):

| methods | plain | leading `def raise` |
|---:|---:|---:|
| 1,600 | 1.33 / 0.29 s | 2.37 / 0.26 s |
| 3,200 | 7.67 / 0.44 s | 19.31 / 0.43 s |
| 6,400 | 78.80 / 0.92 s | 113.35 / 0.89 s |

The reference takes 6.64 s (plain) and 6.51 s (leading-raise) at 6,400.
`fp_audit --gaps --sweep`: 0 FP, gap census unchanged.

Behaviour: within one method, `flow.dead-assignment` rows are now ordered by
write start offset instead of arena order. The set of rows is unchanged. Nested
writes now match the reference's order. A write inside heredoc interpolation
now differs from it (the reference walks in tree order).

## Follow-ups

- #1101: a later explicit-`return` def doesn't stop an earlier same-named
  def's literal from folding (pre-existing).
- #1103: when a project-resolvable call passes a bare local, the callee floor
  still rescans the file per call (`raise e` under a leading `def raise`:
  0.72 / 2.55 / 19.37 s at 1,600 / 3,200 / 6,400 methods).
