# frozen_string_literal: false
# Issue: rigor-rs#437 (https://github.com/rigortype/rigor-rs/issues/437)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

def f(c)
  a = 1; b = a; cc = b; d = cc; s = nil; t = 1
  while c
    if s then y = 1 end          # Q
    if d then y = 2 else t = nil end   # P
    s = t
  end
  if t then y = 3 end
end
