# frozen_string_literal: false
# Issue: rigor-rs#646 (https://github.com/rigortype/rigor-rs/issues/646)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: fires only `s2`. Port: also fires `s1` for `[]`.

h = []
if (h.frozen?; h.is_a?(Hash))
  h.s1
else
  h.s2
end
