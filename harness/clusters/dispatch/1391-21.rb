# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, class-method form of finding 3. Foo methods are def self. as the comment requires.
# Recorded reference/port tuples from the issue:
#   reference ATC; head UM, ATC lost; base ATC

x = Foo.u(1.0..2.0) ? 1 : "s"; x.upcase
