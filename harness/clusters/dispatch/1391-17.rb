# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 6, nf break nil guarding a nil local. Comment B reconfirms this row; not duplicated.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent; base PNR

c = nil; c = 1 if Foo.new.nf(1) { break nil }; c.succ
