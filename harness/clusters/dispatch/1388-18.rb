# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-nil-object
# Row provenance: finding 4, first row. nil? over a project override.
# Recorded reference/port tuples from the issue:
#   reference silent; head ATC falsey; base silent

x = W.a.nil?; puts 1 if x
