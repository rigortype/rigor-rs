# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-w-one
# Row provenance: comment from PR #1401, self.one break value. Same W#go wrapper.
# Recorded reference/port tuples from the issue:
#   reference UM for "x" | Integer; head UM for Integer; base silent

class W
  def go
    self.one { break 'x' }.zork
  end
end
