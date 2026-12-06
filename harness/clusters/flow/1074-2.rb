# Issue: rigor-rs#1074 (https://github.com/rigortype/rigor-rs/issues/1074) — epic-filed finding row (PR #1196)
# Subcluster: F1b
# Row provenance: S11a pre-review disclosure; the loop-carried binding splice
#   declines an element-mutated root, so the post-loop `h` binding loses the
#   reference's `Hash[...]` answer. Pre-existing on master, unchanged by S11a
#   (S8 loop-carried bindings / S11b evaluator-owned bindings own it).
# Recorded reference/port tuples (master a188df91 and PR #1196 head):
#   reference: `call.undefined-method` `nope` for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]
#   port: silent

h = {a: 1}
h[:a] ||= "s"
while c
  h[:a] << 2
end
h.nope
