# frozen_string_literal: false
# Issue: rigor-rs#779 (https://github.com/rigortype/rigor-rs/issues/779)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: exit=1, `for Set[Dynamic[top] | Integer]`
#   port: exit=0, silent
#   ref: silent
#   port: silent (matches)

s = Set.new
s << 1
s.frobnicate_zzz
