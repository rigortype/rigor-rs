# frozen_string_literal: false
# Issue: rigor-rs#1032 (https://github.com/rigortype/rigor-rs/issues/1032)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `` `nope' for "x" | "y" `` — both arms re-establish the `h[:a]` slot record, and the scope join unions them.
#   port: silent. `replay_statements`/`bind_statement` never mint `\u{1f}` records (they only inherit `entry`'s or drop them — the #1013 invariant), so the arm envs have nothing to join. Same family as #313 (the mint machinery), but for the arm-join replay path specifically.
#   reference:

h = {}
h[:a] ||= "s"
if rand > 0
  h = {}
  h[:a] ||= "x"
else
  h = {}
  h[:a] ||= "y"
end
h[:a].nope
