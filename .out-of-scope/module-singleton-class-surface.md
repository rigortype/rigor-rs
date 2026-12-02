# Witnessing `Class`-only methods on a module object (`Marshal.new`)

rigor-rs does not report `new`, `allocate`, `superclass`, `subclasses` or
`attached_object` called on a module constant. A module object is an
instance of `Module`, not `Class`, so the reference reports all five, on
bundled and project-`sig/` modules alike. The port's singleton surface unions
`Class`'s instance methods into every constant's surface, so these calls
resolve. Other typos on a module (`Marshal.zork`) already fire on both engines.

```ruby
Marshal.new        # reference: undefined method `new' for singleton(Marshal)   port: silent
ERB::Util.new      # reference: … for singleton(ERB::Util)                       port: silent
Marshal.superclass # reference: … for singleton(Marshal)                         port: silent
```

## Why this is out of scope

This is a coverage gap, not a false positive. `gap_census.py --sweep` at
master `3d668732`, pin `bbea1bac4` (8 corpora, 427 gaps), counts **zero** gaps
of this shape. The only `singleton(...)` rows are `YAML.load_stream`-style
gaps from other mechanisms. AGENTS.md does not build a coverage slice that is
predicted to close no gaps.

Building it is not free. The fix (skip `Class` in `singleton_bases_lookup` for
a module receiver) first read module-ness from the short-key entry, which
merges namesakes. A project `class Instance` merged with stdlib
`Digest::Instance` read as a module and fired `Instance.new`: two snapshot
FPs (fixtures 70, 177). Reading the toplevel qualified entry instead clears
them, but the hazard family is the one ADR-0042 keeps paying for.

## What would change the decision

A sweep member reporting `undefined method 'new' for singleton(<module>)`
(or one of the other four). The gate-green scratch build is on branch
`scratch/issue-290-module-class-surface` (`5498cebf`). It matches the
reference on the bundled and qualified project-`sig/` rows on #290, and it
keeps a module with its own `def self.new`, or one that `extend`s a module
defining `new`, silent. A lexical `M.new` inside `module Ns` stays a miss. Re-measure on it before building anything.

## Prior requests

- #290: "module singleton .new and other module-singleton surfaces do not
  diagnose"
