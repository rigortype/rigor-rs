# Issue: rigor-rs#1074 (https://github.com/rigortype/rigor-rs/issues/1074) — epic-filed finding row (PR #1196 review round 1)
# Subcluster: F1e
# Row provenance: round-1 Approved verdict, finding 5. The lowering marks a
#   Kernel#loop body `recovery_iterative`, so an `||=` inside it lowers
#   `operand: false` and neither the legacy replay nor the S11a producer mints
#   there — while `for` interiors are silent on BOTH engines, Kernel#loop
#   interiors are not.
# Recorded reference/port tuples (master a188df91 and PR #1196 head):
#   reference: `call.undefined-method` `nope` for "s"; port: silent

loop do
  h = {}
  h[:a] ||= "s"
  h[:a].nope
  break
end
