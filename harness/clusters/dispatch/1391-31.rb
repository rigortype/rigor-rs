# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 5, nam, class-method form.
# Recorded reference/port tuples from the issue:
#   reference ATC; head UM, ATC lost; base ATC

x = Foo.nam(1) { } ? 1 : "s"; x.upcase
