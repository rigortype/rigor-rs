# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-x
# Row provenance: finding 8, dead-assignment. sig is the row's own (W.x only).
# Recorded reference/port tuples from the issue:
#   reference two dead-assignment plus ATC; head one plus ATC

def d; if W.x; y = 1; else; y = 2; end; nil; end
