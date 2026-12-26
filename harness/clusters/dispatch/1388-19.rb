# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-nil-object
# Row provenance: finding 4, second row.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent; base PNR

y = W.a.nil? ? nil : 1; y.succ
