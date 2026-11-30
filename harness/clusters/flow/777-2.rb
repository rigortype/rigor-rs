# frozen_string_literal: false
# Issue: rigor-rs#777 (https://github.com/rigortype/rigor-rs/issues/777)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Array[1 | 2]`
#   port: `for Array`
#   ref: `for Hash[:c | Symbol, 1 | 2]`
#   port: `for Hash`
#   ref: `for Array[0 | 1 | 2]`
#   port: `for Array`

h = {b: 1}
[1].each { h[:c] = 2 }
h.frobnicate_zzz
