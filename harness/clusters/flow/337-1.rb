# Issue: rigor-rs#337 (https://github.com/rigortype/rigor-rs/issues/337)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Surfaced during rigor-rs#309 review. Coverage-loss residual — the reference fires, the port declines (zero-FP-safe side, not a false positive).
#   Reference at e59b7b89: `call.undefined-method` — `frobnicate' for Array[1 | 2 | 3 | Dynamic[top] | Integer]` (the two grown arms converge through the content-join's gradual floor and the union dedups to one carrier). Port: silent — the grown arms keep member evidence that never merges.
#   b.frobnicate # ref fires the same carrier; port silent

b = [1, 2, 3]
begin
  b.unshift("s")
rescue
  nil
end
b.push(6)
b.frobnicate
