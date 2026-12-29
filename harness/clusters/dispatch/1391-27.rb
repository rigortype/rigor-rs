# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 4, b2(bs), class-method form.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base ATC

c = nil; c = 1 if Foo.b2(Mk.new.bs); c.succ
