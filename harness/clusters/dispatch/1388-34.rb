# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-true
# Row provenance: finding 10, second bullet. def self.t: () -> true.
# Recorded reference/port tuples from the issue:
#   reference UM for true; head UM for 1 | true

x = 1; x = W.t if W.t; x.nope
