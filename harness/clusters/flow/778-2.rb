# Issue: rigor-rs#778 (https://github.com/rigortype/rigor-rs/issues/778)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for { a: 1 }` (nothing narrows, the shape stands); port: `for Hash[Symbol, 1]`

h = {a: 1}
h.delete(:zzz)
h.frobnicate_zzz
