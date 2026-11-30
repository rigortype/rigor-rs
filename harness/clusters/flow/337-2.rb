# frozen_string_literal: false
# Issue: rigor-rs#337 (https://github.com/rigortype/rigor-rs/issues/337)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref fires the same carrier; port silent

def f(c)
  b = [1, 2, 3]
  b.unshift("s") if c
  b.push(6)
  b.frobnicate   # ref fires the same carrier; port silent
end
