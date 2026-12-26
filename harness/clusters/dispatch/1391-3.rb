# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 3, ub with a block.
# Recorded reference/port tuples from the issue:
#   reference ATC only; head UM; base silent

x = Foo.new.ub(1.0..2.0) { } ? 1 : "s"; x.upcase
