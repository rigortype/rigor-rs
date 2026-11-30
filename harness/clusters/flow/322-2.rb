# frozen_string_literal: false
# Issue: rigor-rs#322 (https://github.com/rigortype/rigor-rs/issues/322)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: 'frobnicate' for {} port: silent

h = {}
x = (for h[:k] in [["x"]]; end)..9
h.frobnicate          # ref: 'frobnicate' for {}        port: silent
