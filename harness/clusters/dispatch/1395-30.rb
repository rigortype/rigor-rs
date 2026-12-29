# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# probe-project: 1395-ir-a
# Row provenance: comment B, IR.a.each. sig is the issue's one-liner wrapped as a class body.
# Recorded reference/port tuples from the issue:
#   reference UM for Array[Integer] | Integer[2..]; head silent; base for Array

x = IR.a.each { |v| break v if v > 1 }
x.zork
