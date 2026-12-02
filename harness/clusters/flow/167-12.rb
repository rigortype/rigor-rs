# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `for [5]` (the reference appears to drop the index write); port before #154: —; port master: `for [Dynamic[top]]`

w = 5; h = {}; h[w = 6] ||= 1; [w].frob
