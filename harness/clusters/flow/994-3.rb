# frozen_string_literal: false
# Issue: rigor-rs#994 (https://github.com/rigortype/rigor-rs/issues/994)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference / master | port (#985)
#   | `a = [[1]]; a[0] << 2 if rand > 0; a[0] << 3; a.w` | `[Array[1 \| Dynamic[top] \| Integer]]` | silent |

a = [[1]]; a[0] << 2 if rand > 0; a[0] << 3; a.w
