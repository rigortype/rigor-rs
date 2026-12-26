# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-w-one
# Row provenance: comment from PR #1401, break in self.one. The issue writes self.one and says the implicit form drops self. Wrapped in W#go so self is a W instance; the issue does not spell the wrapper.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent; base PNR

class W
  def go
    x = self.one { break nil }; c = nil; c = 1 if x; c.succ
  end
end
