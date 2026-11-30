# frozen_string_literal: false
# Issue: rigor-rs#757 (https://github.com/rigortype/rigor-rs/issues/757)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `flow.unreachable-branch@6:15`, `flow.dead-assignment@10:5` only.
#   reference: `flow.unreachable-branch@6:15`, `flow.dead-assignment@10:5` only.
#   port: adds `flow.always-truthy-condition@9:6`.

def f(c)
  t = 1
  @pos = 0
  @pos += 1
  while c
    if false; t = nil; end
    @pos = @pos + 1
  end
  if t
    y = 3
  end
end
