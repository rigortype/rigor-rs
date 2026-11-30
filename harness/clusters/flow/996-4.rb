# frozen_string_literal: false
# Issue: rigor-rs#996 (https://github.com/rigortype/rigor-rs/issues/996)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref `[[1]]`; port `[Array[1 | Dynamic[top] | Integer]]`

a = [[1]]; X ||= (a.first << 2); a.w
