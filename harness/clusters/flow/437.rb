# Issue: rigor-rs#437 (https://github.com/rigortype/rigor-rs/issues/437)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   This costs coverage, and the reference fires where the port does not. Found by the #422 design review:
#   That moves the port toward the reference, but it adds folds. Adding folds is not automatically parity-safe, because the port's loop semantics differ from the reference's (see #435, where an added fold would turn into an FP). Gate it on the sweep, and land #435 first or together with it.
#   - [ ] o6 and o10 fire `always-truthy@8:6` on the port, matching the reference.

def f(c)
  a = 1; b = a; cc = b; d = cc; s = nil; t = 1
  while c
    if s then y = 1 end          # Q
    if d then y = 2 else t = nil end   # P
    s = t
  end
  if t then y = 3 end
end
