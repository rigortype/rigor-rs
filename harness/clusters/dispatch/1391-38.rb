# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo-u
# Row provenance: comment from PR #1401, overload selection by argument, inside class Foo. Wrapped in Foo#go so self is a Foo instance; a class-body self.u would be a singleton call, and the spelled sig is an instance method.
# Recorded reference/port tuples from the issue:
#   reference ATC only; head UM upcase for 1; base silent

class Foo
  def go
    x = self.u(1.0..2.0) ? 1 : "s"; x.upcase
  end
end
