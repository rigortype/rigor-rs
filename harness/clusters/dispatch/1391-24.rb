# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 3, bx, class-method form.
# Recorded reference/port tuples from the issue:
#   reference ATC; head PNR, ATC lost; base ATC

c = 1; c = nil if Foo.bx(Box.new("s")); c.succ
