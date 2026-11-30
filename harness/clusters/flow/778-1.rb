# Issue: rigor-rs#778 (https://github.com/rigortype/rigor-rs/issues/778)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for { b: 2 }` (the pair is gone); port: `for Hash[Symbol, 1 | 2]`

h = {a: 1, b: 2}
h.delete(:a)
h.frobnicate_zzz
