# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 4, b2 with Mk.new.bi.
# Recorded reference/port tuples from the issue:
#   reference ATC only; head PNR; base silent

c = 1; c = nil if Foo.new.b2(Mk.new.bi); c.succ
