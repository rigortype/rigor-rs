# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: finding 4, b2 with Mk.new.bs, nil-unless-truthy.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

c = nil; c = 1 if Foo.new.b2(Mk.new.bs); c.succ
