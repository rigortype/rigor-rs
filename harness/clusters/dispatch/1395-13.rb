# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: finding 7, Integer.name with a block. The / is a line break.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent

x = Integer.name { 1 } ? 1 : nil
x.succ
