# frozen_string_literal: false
# Issue: rigor-rs#993 (https://github.com/rigortype/rigor-rs/issues/993)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (#985) | master
#   | `a = [[]]; a[0] << 1; x = a[0]; x << "s"; a[0].w` | silent | FP | FP (pre-existing) |

a = [[]]; a[0] << 1; x = a[0]; x << "s"; a[0].w
