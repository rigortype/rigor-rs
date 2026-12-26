# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 6, break in an instance block call with arguments.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM upcase for Integer; base silent

x = Foo.new.idb(1) { break "s" }; x.upcase
