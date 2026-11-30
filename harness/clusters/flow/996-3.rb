# frozen_string_literal: false
# Issue: rigor-rs#996 (https://github.com/rigortype/rigor-rs/issues/996)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref `Array[Dynamic[top] | Hash[Dynamic[top], Dynamic[top]]]`; port `Array[Dynamic[top] | Hash]`

a = [[]]; a.first.push(**{}); a.w
