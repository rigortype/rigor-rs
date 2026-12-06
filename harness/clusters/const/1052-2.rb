# Issue: rigor-rs#1052 (https://github.com/rigortype/rigor-rs/issues/1052)
# Subcluster: Ke
# Row provenance: second row of the issue's probe table
# Recorded reference/port tuples from the issue:
#   x=1; M::A = [1, x]; M::A.bogus — reference fires for [1, Dynamic[top]]; port silent

x = 1
M::A = [1, x]
M::A.bogus
