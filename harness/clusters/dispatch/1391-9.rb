# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 4, b2(Mk.new.bi) condition.
# Recorded reference/port tuples from the issue:
#   reference UM plus ATC; head silent; base UM

x = Foo.new.b2(Mk.new.bi) ? "s" : 1; x.upcase
