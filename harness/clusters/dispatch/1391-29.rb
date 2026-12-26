# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 4, b2(bi) condition, class-method form.
# Recorded reference/port tuples from the issue:
#   reference UM plus ATC; head silent; base UM plus ATC

x = Foo.b2(Mk.new.bi) ? "s" : 1; x.upcase
