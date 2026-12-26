# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 7, message drift. String, Symbol, Float, Range and Array variants are not separate spelled inputs.
# Recorded reference/port tuples from the issue:
#   reference UM for 1; head UM for Integer; base silent

x = Foo.new.idb(1) { }; x.upcase
