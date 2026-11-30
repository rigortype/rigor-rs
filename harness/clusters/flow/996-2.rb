# frozen_string_literal: false
# Issue: rigor-rs#996 (https://github.com/rigortype/rigor-rs/issues/996)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref `Array[Dynamic[top] | Range]`; port `Array[Dynamic[top]]`

a = [[]]; a.first << (1..2); a.w
