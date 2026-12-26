# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 3, ub, class-method form.
# Recorded reference/port tuples from the issue:
#   reference ATC; head UM; base silent

x = Foo.ub(1.0..2.0) { } ? 1 : "s"; x.upcase
