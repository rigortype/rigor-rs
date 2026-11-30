# frozen_string_literal: false
# Issue: rigor-rs#372 (https://github.com/rigortype/rigor-rs/issues/372)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   operand local-write narrowing: ref fires `for 1`; port declines

puts(q = 1); q.frobnicate
