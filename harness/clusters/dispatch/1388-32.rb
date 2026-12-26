# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-x
# Row provenance: finding 8, always-raises on a literal return. sig is the row's own (W.x only).
# Recorded reference/port tuples from the issue:
#   reference always-raises on both arms plus ATC; head one arm plus ATC

if W.x; 1/0; else; 2/0; end
