# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 4, b2(Mk.new.bs) condition. The issue marks this cell silent (fixed); transcribed, not dropped.
# Recorded reference/port tuples from the issue:
#   reference silent; head silent (fixed); base FP UM

x = Foo.new.b2(Mk.new.bs) ? "s" : 1; x.upcase
