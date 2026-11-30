# Issue: rigor-rs#339 (https://github.com/rigortype/rigor-rs/issues/339)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference at e59b7b89: `call.undefined-method` — `frobnicate' for "x" | Array[1 | Dynamic[top] | Integer]` (only the Tuple arm widens; the union itself is the receiver and still witnesses). Port: silent — the union of a grown collection arm and a non-carrier arm is declined wholesale.
#   The zero-FP line is that the port may not merge the arms into a single nominal (that direction caused the #309 FP family); firing on the preserved union receiver is the reference's actual behaviour.
#   Still a coverage gap. `def f(c); a = c ? [1] : "x"; a.push(3); a.frobnicate; end`: the reference fires `frobnicate for "x" | Array[1 | Dynamic[top] | Integer]` @4:5, and the port is silent.

def f(c)
  a = c ? [1] : "x"
  a.push(3)
  a.frobnicate
end
