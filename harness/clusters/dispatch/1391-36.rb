# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-w-one
# Row provenance: comment from PR #1401, self.one as the condition. Same W#go wrapper.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent; base PNR

class W
  def go
    c = nil; c = 1 if self.one { break nil }; c.succ
  end
end
