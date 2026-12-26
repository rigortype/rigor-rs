# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment B, break 'a' if v > 1. The following lines are the issue's y = x ? 1 : 's' / y.upcase.
# Recorded reference/port tuples from the issue:
#   reference UM upcase for 1; head silent

x = [1, 2].each { |v| break 'a' if v > 1 }
y = x ? 1 : 's'
y.upcase
