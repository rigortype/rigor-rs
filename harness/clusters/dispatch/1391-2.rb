# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 3, second row.
# Recorded reference/port tuples from the issue:
#   reference UM plus ATC; head silent; base UM

x = Foo.new.u(1.0..2.0) ? "s" : 1; x.upcase
