# frozen_string_literal: false
# Issue: rigor-rs#993 (https://github.com/rigortype/rigor-rs/issues/993)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (#985) | master
#   | `a = [[]]; a.first << 1; x = a.first; x << "s"; a.first.w` | silent | `for Array[Dynamic[top] \| Integer]` | silent |

a = [[]]; a.first << 1; x = a.first; x << "s"; a.first.w
