# Issue: rigor-rs#1052 (https://github.com/rigortype/rigor-rs/issues/1052)
# Subcluster: Ke
# Row provenance: first row of the issue's probe table
# Recorded reference/port tuples from the issue:
#   M::S = "x#{1}"; M::S.bogus — reference fires for String; port silent

M::S = "x#{1}"
M::S.bogus
