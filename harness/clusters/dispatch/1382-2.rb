# Issue: rigor-rs#1382 (https://github.com/rigortype/rigor-rs/issues/1382)
# Subcluster: model
# probe-project: 1382-f23
# Row provenance: C, first row. Repeated type variables that union to more than one type.
# Recorded reference/port tuples from the issue:
#   reference UM for 1 | 2.5; head silent; base UM for Integer

G.new.pick(1, 2.5).nope
