# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-literal
# Row provenance: finding 6, comparison with false.
# Recorded reference/port tuples from the issue:
#   reference UM and ATC; head UM on both arms

x = W.x; if x == false then x.nope else x.nope end
