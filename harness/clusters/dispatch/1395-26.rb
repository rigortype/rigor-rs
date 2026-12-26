# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment B, joined break value used as a condition.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = [1, 2].each { |v| w = 'x'; w = 'a' if v; break w }
y = x ? 1 : nil
y.succ
