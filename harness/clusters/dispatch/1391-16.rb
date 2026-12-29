# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 6, nf break nil as a condition. Comment B reconfirms this row; not duplicated.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM; base silent

x = Foo.new.nf(1) { break nil } ? 1 : "s"; x.upcase
