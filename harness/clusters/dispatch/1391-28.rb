# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 4, b2(bi), class-method form.
# Recorded reference/port tuples from the issue:
#   reference ATC; head PNR, ATC lost; base ATC

c = 1; c = nil if Foo.b2(Mk.new.bi); c.succ
