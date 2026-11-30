# Issue: rigor-rs#778 (https://github.com/rigortype/rigor-rs/issues/778)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Hash[Symbol, 1]`; port: `=` (matches — the unknown key takes the ordinary widening)

h = {a: 1}
k = :a
h.delete(k)
h.frobnicate_zzz
