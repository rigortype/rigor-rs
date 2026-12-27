# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# probe-project: 1395-zork
# Row provenance: finding 6, splat used as a condition. The / is a line break.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent

y = Integer.zork(*ARGV) ? 1 : nil
y.succ
