# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment A, same with if w then break 1 else break nil end.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = [1, 2].each { |v| w = nil; w = 'a' if v; if w then break 1 else break nil end }
x.first
