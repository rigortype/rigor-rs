# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 3, rb string branch, class-method form.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM plus ATC; base silent

x = Foo.rb(1..2) { } ? "s" : 1; x.upcase
