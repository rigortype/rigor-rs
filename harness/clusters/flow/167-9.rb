# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `got [5]`; port before #154: —; port master: `got [Dynamic[top]]`

w = 5; (w = 5) rescue nil; 1.fdiv([w])
