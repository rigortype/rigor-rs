# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 5, lit, class-method form.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM plus ATC; base silent

x = Foo.lit(1) { } ? "s" : 1; x.upcase
