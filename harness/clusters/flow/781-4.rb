# frozen_string_literal: false
# Issue: rigor-rs#781 (https://github.com/rigortype/rigor-rs/issues/781)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Array[1 | Dynamic[top] | Integer]`
#   port: `for Array`
#   ref: `for Array[1 | Dynamic[top] | Integer]` port: `for Array`
#   ref: `for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]` port: `for Hash`
#   ref: `for Array[Dynamic[top]]` port: `for Array`
#   ref: `for Hash[Dynamic[top] | Symbol, 1 | Dynamic[top]]` port: `for Hash`

def m
  h = {a: 1}
  h[:b] = 2
  h.frobnicate_zzz
end
