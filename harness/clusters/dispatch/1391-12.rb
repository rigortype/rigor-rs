# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 5, interface parameter.
# Recorded reference/port tuples from the issue:
#   reference ATC only; head UM; base silent

x = Foo.new.nam(1) { } ? 1 : "s"; x.upcase
