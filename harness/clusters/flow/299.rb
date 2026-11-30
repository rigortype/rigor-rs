# frozen_string_literal: false
# Issue: rigor-rs#299 (https://github.com/rigortype/rigor-rs/issues/299)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: fires 'undefined method foo for nil' port: silent

h = nil
for h[:a] in [1]; end
h.foo   # ref: fires 'undefined method foo for nil'   port: silent
