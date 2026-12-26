# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-nil-rcd
# Row provenance: finding 4, union with a record and a class that overrides nil?.
# Recorded reference/port tuples from the issue:
#   reference silent; head ATC falsey; base silent

x = W.e.nil?; puts 1 if x
