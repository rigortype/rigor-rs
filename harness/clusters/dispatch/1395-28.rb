# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment B, break nil unless Integer. Same two following lines.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = [1, 2].each { |v| break nil unless Integer; break 'a' }
y = x ? 1 : nil
y.succ
