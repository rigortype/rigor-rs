# Unify flow analysis on one threaded Scope evaluator

Status: proposed 2026-11-30 (issue
[#1076](https://github.com/rigortype/rigor-rs/issues/1076), epic
[#1074](https://github.com/rigortype/rigor-rs/issues/1074), plan
[#1069](https://github.com/rigortype/rigor-rs/issues/1069))

## Context

[ADR-0022](0022-control-flow-scopes-and-facts.md) chose the reference's
edge-aware immutable scopes as a parity surface, and
[ADR-0038](0038-flow-substrate-incremental-narrowing.md) chose to complete that
substrate incrementally under an "unmodeled construct ⇒ decline" backstop. The
implementation did not converge on one substrate. It grew parallel walkers,
each with its own environment, join and exit predicate, so a control-flow
construct has to be repaired once per walker and each review finds the
neighbouring construct or the neighbouring walker.

Measured in the 2026-11-27 issue snapshot (#1069):

- 156 of 336 open issues (46%) were in the F1 flow-environment cluster. The
  frozen absorbed list is now 158 after two follow-ups were added.
- 81 of the 104 PRs merged since 2026-11-20 spawned follow-ups, 237 follow-up
  references in total. Follow-ups outpace closures by design while the same
  mechanism is patched piecemeal.
- The retry lineage needed eight PRs and still ends in the absorbed issue
  #1031: port `eval_retried_begin` wholesale.

The structural comparison at `origin/master` `c6e8764c` and reference pin
`bbea1bac` is:

| Aspect | Reference (`reference/rigor`) | Port |
|---|---|---|
| Environment | one immutable `Rigor::Scope` with locals, ivars, cvars, globals, indexed and method-chain narrowings, guard records, constant narrowings, origins, match frame and the other flow fields (`lib/rigor/scope.rb:27-36`) | `TypeEnv = HashMap<LocalKey, TypeId>` (`crates/rigor-infer/src/lib.rs:113`), plus `Facts` in `class_narrowing`, the collection env in `collection_shape`, `match_globals`, `ScopedEnv` in `rigor-rules` and `SigEnv` in sig-gen |
| Join | `Scope#join`, `join_bindings` and `build_joined_scope` (`scope.rb:2646`, `:2798`, `:2815`) union both sides and apply a per-field rule | `join_flow_envs` widens disagreement to `Dynamic` (`flow_writes.rs:2207`); other walkers use `join_arm_envs`, `join_cenv`, `coll_join_envs`, `loop_edges`, `guard_suppression`, `join_mutation_content` and more |
| Exit predicate | `branch_unconditionally_exits?`, `branch_terminates?` and `branch_certainly_exits?` (`inference/statement_evaluator.rb:9674`, `:9708`, `:9720`) | at least six syntactic predicates: `class_narrowing::{stmt_terminates, branch_terminates, branch_certainly_exits}`, `dead::{stmt_exits, stmt_bot, arm_exits}`, `collection_shape::coll_arm_terminates` and `flow_eval::always_exits` |
| Retry | `eval_retried_begin` re-evaluates the begin paths under the widened entry (`statement_evaluator.rb:3206`) | `retry_edge.rs` names the reads the edge can change and every walker declines them; its header says the port's walkers replay a `begin` once in source order |
| Loops and block write-back | one `BodyFixpoint.converge`, cap 3 (`inference/body_fixpoint.rb:26`, `:36`) | loop-cap, `LoopContinuation::{Fixpoint, Structural}`, `loop_edges`, the jump-loop overlay and `dead_positions` back-edge handling |
| Read typing | one forward evaluator pass | the forward walkers plus a backward reaching-definitions walk in `reach.rs` |

Modules pattern-match the same control-flow nodes separately: excluding tests,
`Node::If` appears in 26 modules, `Node::BeginRescue` in 26, `Node::Loop` in
23 and `Node::MultiWrite` in 22 (#1069 §1.2). This is not a missing row in a
decision table; it is the cost of having several decision tables.

## Decision

Unify flow analysis on one threaded, immutable `Scope` evaluator. The normative
semantics remain the reference's; only the Rust representation is ours
([ADR-0002](0002-diagnostic-set-parity.md)).

1. **One `Scope` type.** Mirror `Rigor::Scope` field by field: locals, ivars,
   cvars, globals, indexed and method-chain narrowings, declaration and
   publication marks, origins, optimistic and construction facts, repeated
   `||=` writes, constant narrowings, guard records, bot guard classes,
   declared refinements, match frame, lexical nesting, self-type and the block
   self/opacity flags. A transition returns a new scope. `join` follows
   `Scope#join` / `join_bindings` / `build_joined_scope` field by field:
   bindings present on both sides union their types, half-bound names are
   handled by the evaluator's nil-injection rule, and non-type fields use the
   reference's per-field union, intersection, keep-or-drop rule. A
   disagreement is never widened to `Dynamic` merely because two branches
   differ.
2. **One evaluator.** Port `StatementEvaluator`'s evaluation order and jump
   edges. Predicate evaluation records the normal/post scope plus truthy and
   falsey edge scopes; exceptional and non-returning paths are represented as
   the reference represents them, with `bot` for unreachable continuations.
   The evaluator records the scope at each node in one per-node scope table,
   and diagnostic rules read only that table. No rule may run a parallel
   control-flow walk to reconstruct the environment.
3. **One termination predicate.** Termination is the reference's
   `branch_terminates?`: syntactic exit under `branch_unconditionally_exits?`
   **or** the branch's evaluated type is `Bot`. The stricter syntactic-only
   `branch_certainly_exits?` remains a separate predicate for the joins that
   use it, including its project-method shadowing test. `redo` and `retry`
   are not exits.
4. **One capped fixpoint.** Loops, captured-local block write-back and content
   convergence use one port of `BodyFixpoint.converge` with cap 3. The body
   may run zero times, so the seed binding remains a join constituent; on the
   final iteration value-pinned constituents widen to their nominal base and
   still-moving locals collapse to the reference's `Dynamic[top]` floor.
5. **Retry by re-evaluation.** A retrying begin is evaluated again under the
   widened entry exactly as `eval_retried_begin` does; no consumer-specific
   decline table substitutes for that control-flow edge.
6. **Legacy walkers are deleted.** A walker, environment representation, join
   or exit predicate is removed once its consumers have switched. Keeping it
   available "just in case" recreates the split this ADR exists to end.

### Representation decisions for S3

- **Persistent maps.** Scope fields use persistent hash-array-mapped tries
  from `imbl` (`imbl::HashMap`, `imbl::HashSet` and, where ordered history is
  needed, `imbl::Vector`). Cloning a scope is O(1), a field transition shares
  the untouched structure, and joins can iterate deterministic key sets
  without cloning every binding at every assignment. Copy-on-write
  `HashMap`/`BTreeMap` snapshots are rejected: assignment-heavy bodies make
  them O(n) per write and therefore O(n²) per body. A hand-rolled overlay
  chain is rejected: lookup cost and join complexity grow with chain length,
  and its invariants would be ours rather than a tested data structure's.
  `rpds` is the fallback if `imbl` cannot meet the pinned MSRV or licence
  review, but S3 starts with `imbl` (current release series supports Rust
  1.85; the workspace MSRV is 1.88).
- **`TypeId` interning.** Scope values store copyable interned `TypeId`s. The
  interner remains append-only and hash-consed, so `TypeId` identity is
  structural equality within one evaluation unit. Scope transitions and joins
  receive `&mut Interner` only because constructing a union or narrowed type
  may append a new carrier; they never mutate an existing scope. One interner
  owns all scopes in one file evaluation. A raw `TypeId` or scope must never
  cross interners, be written to the incremental cache, or be reused after
  its evaluation unit is dropped; cached or cross-file facts are re-interned
  from their structural representation. Debug assertions may compare the
  interner `uid` where a boundary is easy to misuse.

## FP safety

- ADR-0038's "unmodeled construct ⇒ decline" discipline remains the keystone.
  The fully-modelled/decline evidence travels on `Scope` values with the
  reference marks, so an unmodeled control-flow form makes dependent facts
  unknown rather than manufacturing a narrowing.
- New machinery lands in shadow first. A neutral slice must produce zero
  diagnostic change and no consumer may read the new path yet.
- A switch slice moves one consumer behind a flag that defaults on. If review
  finds a landing-blocking defect after the capped rounds, the slice can land
  with the flag off and the blocking rows recorded on the epic.
- Gates are `run.rb`, the flow cluster row run, the standing-set `fp_audit`
  for switch slices, and the zero-diff sweep subset for neutral slices. A
  suppression is proven only when its must-still-fire controls still fire.

## Performance budget

`check` time on the standing large tree must stay within +10% of master at
each slice. The persistent representation is part of the design, not an
optimisation to retrofit: scope clones are frequent, and copying flat maps at
each write would violate the budget. The deletion slices (S14/S15) are
expected to make analysis faster by retiring duplicate walkers and the
backward reachability pass; measure, do not assume.

## Migration

The migration is the flow epic's slice sequence (#1074). One slice is one PR.

| Slice | Scope | Kind |
|---|---|---|
| S0 | repro-row corpus under `harness/clusters/flow/` plus `run.py` | neutral |
| S1 | this ADR | docs / human review |
| S2a | port the three exit predicates into `exits.rs` and table disagreements | neutral |
| S2b | switch `class_narrowing` and `dead` to `exits.rs` | switch |
| S2c | switch `collection_shape` and `flow_eval::always_exits`; delete legacy predicates | switch |
| S3 | `Scope` type and fieldwise join rules, unit tests only | neutral |
| S4 | evaluator core in shadow, with the per-node scope table and old/new/oracle diff report | neutral |
| S5 | narrowing in shadow | neutral |
| S6 | switch always-truthy and possible-nil readers to Scope | switch |
| S7 | loops in shadow through `BodyFixpoint` | neutral |
| S8 | switch loop consumers and delete the loop overlays | switch |
| S9 | exceptions in shadow, including `eval_retried_begin` | neutral |
| S10 | switch exception consumers and delete retry decline tables | switch |
| S11a-e | side tables: indexed narrowing, match frame, mutation/content join, element-read, alias floor | switch each |
| S12 | blocks, closures and def bodies | switch |
| S13 | multi-assign, op-write and operand binders | switch |
| S14 | delete `class_narrowing`'s and `collection_shape`'s own envs | neutral |
| S15 | delete the backward reach walk and duplicated dead-position machinery; re-time | neutral |
| S16 | final corpus run, bulk close, close the epic | ops |

S0 and S2 may proceed before this ADR is accepted, as approved in #1069. S3
and later wait for acceptance.

## Relationship to ADR-0022 and ADR-0038

This ADR **affirms ADR-0022** rather than superseding it: the edge-aware,
immutable scope model was already the parity surface. What changes is the
implementation discipline: there is one scope representation and one evaluator,
not a family of partial approximations.

This ADR **amends ADR-0038's migration plan** where that plan completed the
substrate per rule on the threaded `flow_eval`. `flow_eval` is one of the
parallel walkers that caused the split; new per-rule flow state is no longer
accepted. ADR-0038's FP-safety backstop, block-scope caution and measured-gate
discipline remain in force, now carried by the unified `Scope`.

## Considered options

- **Keep the walkers and patch per construct** — the status quo. Rejected:
  follow-ups outpace closures, because every construct must be fixed once per
  walker and each walker has a different join and exit semantics.
- **Middle path: unify only exit predicates and port `eval_retried_begin` onto
  the old walkers** — rejected: fewer PRs now, but the environment split and
  the `Dynamic` join remain, so F1d/F1e/F1f/F1g continue spawning independent
  follow-ups.
- **A mutable scope threaded through a visitor** — rejected in ADR-0022 and
  still rejected: immutable snapshots are the reference design and prevent
  branch aliasing bugs.
- **Copy-on-write standard-library maps** — rejected on the performance
  budget: O(n) copying at each write is exactly what a threaded evaluator does
  most often.
- **A bespoke overlay/delta chain** — rejected: lookup and join complexity
  move into invariants we would have to invent and test, while mature
  persistent-map crates already provide the required structure.

## Measured outcome

To be filled per slice on the epic and in the slice PRs: absorbed issues
closed by the cluster row run, diagnostic diff, standing-set FP audit for
switch slices, and `check` timing against master. The ADR itself changes no
behaviour.
