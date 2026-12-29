# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-self
# Row provenance: comment A, finding 3, rb integer branch, class-method form.
# Recorded reference/port tuples from the issue:
#   reference UM; head ATC, UM lost; base UM

x = Foo.rb(1..2) { } ? 1 : "s"; x.upcase
