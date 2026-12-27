# Issue: rigor-rs#1382 (https://github.com/rigortype/rigor-rs/issues/1382)
# Subcluster: model
# probe-project: 1382-f23
# Row provenance: C, third row.
# Recorded reference/port tuples from the issue:
#   reference UM for nil; head silent; base UM for nil plus a wrong ATC

a = G.new.pick(nil, 1); a.nope unless a
