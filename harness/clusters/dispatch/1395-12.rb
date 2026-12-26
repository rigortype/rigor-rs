# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: finding 7, Integer.method. The / is a line break.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent

x = Integer.method(:a) ? 1 : nil
x.succ
