# frozen_string_literal: false
# Issue: rigor-rs#757 (https://github.com/rigortype/rigor-rs/issues/757)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `flow.unreachable-branch@6:15`, `flow.dead-assignment@10:5` only.
#   port: adds `flow.always-truthy-condition@9:6`.

def f(c, k)
  t = 1; x = 0
  @y = x
  x = k
  while c
    if false; t = nil; end
    @y = @y + 1
  end
  if t
    y = 3
  end
end
