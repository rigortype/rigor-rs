# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: comment C, receiverless fold inside Foo#go.
# Recorded reference/port tuples from the issue:
#   reference PNR on c.succ; head and base ATC falsey, PNR missing

class Foo; def go; c = nil; c = 1 if fold(nil) { |a, e| e }; c.succ; end; end
