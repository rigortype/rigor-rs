# frozen_string_literal: false
# Issue: rigor-rs#596 (https://github.com/rigortype/rigor-rs/issues/596)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: silent. Port (master and PR head): fires `for "s" | 1`. The single-statement `(h.is_a?(Hash))` form already matches. `guarded_locals_into` should reach the last statement of a multi-statement parenthesized predicate.

h = {a: 1}
h[:a] ||= "s"
if (1; h.is_a?(Hash))
  h[:a].frobnicate
end
