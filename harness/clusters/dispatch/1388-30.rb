# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-bool
# Row provenance: finding 7, tap on a bool return.
# Recorded reference/port tuples from the issue:
#   reference and base silent; head UM nope for bool

x = W.b.tap { |v| v.nope }
