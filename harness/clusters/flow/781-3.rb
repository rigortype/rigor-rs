# frozen_string_literal: false
# Issue: rigor-rs#781 (https://github.com/rigortype/rigor-rs/issues/781)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]`
#   port: `for Hash`
#   ref: `for Array[1 | Dynamic[top] | Integer]`
#   port: `for Array`
#   ref: `for Array[1 | Dynamic[top] | Integer]` port: `for Array`
#   ref: `for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]` port: `for Hash`

def m
  c = [1]
  c << 2
  c << 3
  c.nope
end
