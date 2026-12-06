# Issue: rigor-rs#1052 (https://github.com/rigortype/rigor-rs/issues/1052)
# Subcluster: Ke
# Row provenance: third row of the issue's probe table
# Recorded reference/port tuples from the issue:
#   x=1; M::H = { a: x }; M::H.bogus — reference fires for { a: Dynamic[top] }; port silent

x = 1
M::H = { a: x }
M::H.bogus
