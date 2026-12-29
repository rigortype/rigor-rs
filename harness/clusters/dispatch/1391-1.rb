# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 3, first row. Rejected type argument also rejects an overload.
# Recorded reference/port tuples from the issue:
#   reference ATC only; head UM upcase for 1; base silent

x = Foo.new.u(1.0..2.0) ? 1 : "s"; x.upcase
