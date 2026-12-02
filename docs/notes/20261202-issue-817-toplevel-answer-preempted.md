# #817 — a toplevel constant answer the reference's earlier rungs preempt (PR #1135)

Fold of rigor-rs#817's last open comment: the residuals the #288 / PR #1132
review found in `SourceIndex::qualified_head_shadowed`. Merged as `ff5f6554`.

## Problem

Every bundled-name mint keyed the whole spelling at the root after a
lexical-only shadow check: the bare and qualified singleton gates, the `.new`
mint, class-guard operands, rescue members, the ENV object-constant arm and
the singleton-bot arm. The reference (`Reflection.lexical_constant_type`)
reaches the toplevel spelling only at its LAST rung:

1. `Module.nesting`, innermost first
2. the enclosing class's project ancestors (`ancestor_constant_type`)
2.5. for a path, the segment walk (`walk_constant_path`: the head goes
   through nesting, then ancestors, then the top level, via `path_head_owner`;
   each later segment is looked up in the owner, then in its ancestors)
3. the toplevel whole spelling

The port therefore fired on correct code wherever rung 2 or 2.5 answered a
project class: `include Lib` / `< Base` with `Lib::Digest::SHA256` or
`Base::Logger`, a compact `class Foo::Digest::SHA256` read inside
`module Foo`, and `case`/`is_a?` on those spellings.

## What landed

- `crates/rigor-infer/src/const_preempt.rs`:
  - `Typer::toplevel_answer_preempted(name, prefix, boundaries)` is the
    value-read ladder.
  - `toplevel_class_guard_preempted` is the class-guard ladder
    (`Narrowing.resolve_class_name_lexically`): class-known step 1, no
    whole-name ancestor rung, and a step-2.5 tail that accepts classes only.
  - Both are decline-only. Every ancestor world (chain, retro, master) is
    unioned, and step 2.5 tries every candidate head owner, not the one
    the reference settles on.
  - Nesting comes from the header boundaries, so a compact `class Foo::Bar`
    offers `Foo::Bar` only.
  - Ancestor scopes are memoized per class on the Typer.
- `SourceIndex::project_declares_nested_constant` adds the toplevel-reopen
  carve-out on the walk-gap `classes` fallback. Without it, a toplevel
  `class Integer` reopen bound `Foo::Integer` and declined every reopened core
  read inside any namespace (caught by `nested_constant_write_owns_the_reopen_read`).
- `qualified_head_shadowed` is removed.
- Incidental coverage: a head that names a project namespace (or only a
  value) with no matching tail now falls to the top level, as the reference
  does. `module Foo; module Digest; end` and `Digest = Object` fire
  `for Digest::SHA256` again.

## Measured outcome

- About 20 PR probe rows and about 60 reviewer probes are tuple-identical,
  messages included.
- `fp_audit --gaps --sweep`: 0 FP. Per-corpus counts are identical to master
  (1927 matched), so the sweep corpora contain none of these shapes.
- Real project config (gitlab-foss/lib, mastodon/app from the corpus root):
  output byte-identical to master.
- Timing on gitlab-foss/lib: flat (about 35s against master's 37–49s).
- Review: Opus 5.5, two rounds, Approved. Round 1 findings 1 and 3 were
  fixed in round 2.

## Recorded follow-ups (no new issues)

- #709 (single resolver), two comments:
  - Path-write census over-bind: `module Foo; Digest::SHA256 = 1` now
    declines a read master and the reference fire on.
  - The every-owner step 2.5 loses a row where the reference's owner misses
    and another candidate's ancestor holds the tail.
- #961: an RBS-only project-`sig/` mixin (`include Lib` with sig
  `Lib::Logger`) is a pre-existing FP. It is the external-entry
  (`external_constant_owner`, upstream #1698) residual.
- #817 is reopened for its body's rows 2–4. All three were re-probed on
  `ff5f6554`: the port is silent and the reference fires. Row 2 is nested
  sig-module singleton lookup, row 3 is flat-decl `self.` member context,
  and row 4 is a shadowed core param head.
