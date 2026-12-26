# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 3, rb with a block, integer branch.
# Recorded reference/port tuples from the issue:
#   reference UM; head silent; base UM

x = Foo.new.rb(1..2) { } ? 1 : "s"; x.upcase
