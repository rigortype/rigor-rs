# frozen_string_literal: false
# Issue: rigor-rs#704 (https://github.com/rigortype/rigor-rs/issues/704)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method@15:12` — undefined method `zz` for `"b"` (plus the shared `flow.unreachable-branch@11:7`)
#   port: silent — master and head identical.

def f(c, u)
  a = 1; b = a; cc = b; d = cc
  s = u
  s = 1 if c
  s = s.to_s if c
  w = 1
  y = nil
  while c
    if s then y = 1 end
    if false
      d = nil
    end
    s = (if d then 2 else w = "x"; 3 end)
  end
  "abc"[w].zz
end
