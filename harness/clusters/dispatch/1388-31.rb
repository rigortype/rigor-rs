# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-comparable
# Row provenance: finding 8, first row. unless on a Comparable return.
# Recorded reference/port tuples from the issue:
#   reference UM succ for nil; head silent; base PNR

c = nil; c = 1 unless W.a; c.succ
