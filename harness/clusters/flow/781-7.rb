# frozen_string_literal: false
# Issue: rigor-rs#781 (https://github.com/rigortype/rigor-rs/issues/781)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Hash[Dynamic[top] | Symbol, 1 | Dynamic[top]]` port: `for Hash`

def m
  c = [1]
  c.nope
end
