# frozen_string_literal: false
# Issue: rigor-rs#322 (https://github.com/rigortype/rigor-rs/issues/322)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: 'frobnicate' for Hash[…] port: silent

h = {}
for h[:k] in []
  h.frobnicate        # ref: 'frobnicate' for Hash[…]   port: silent
end
