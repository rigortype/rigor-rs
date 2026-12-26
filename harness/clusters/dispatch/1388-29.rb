# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-literal
# Row provenance: finding 6, nil return after nil?.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM nope for nil; base silent

x = W.n; return if x.nil?; x.nope
