# frozen_string_literal: false
# Issue: rigor-rs#339 (https://github.com/rigortype/rigor-rs/issues/339)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

def f(c)
  a = c ? [1] : "x"
  a.push(3)
  a.frobnicate
end
