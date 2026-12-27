# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment A, same with break w.size if w; break nil.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = [1, 2].each { |v| w = nil; w = 'a' if v; break w.size if w; break nil }
x.first
