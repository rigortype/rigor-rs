# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# probe-project: 1395-ir
# Row provenance: finding 7, last row. sig is the issue's IR. The / is a line break.
# Recorded reference/port tuples from the issue:
#   reference UM hash.nope for Integer; head silent

x = IR.y { |v| if (w = IR.o); break w; end }
x.hash.nope
