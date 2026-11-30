# frozen_string_literal: false
# Issue: rigor-rs#321 (https://github.com/rigortype/rigor-rs/issues/321)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: 'frobnicate' for Array[1|2|Dynamic|Integer] port: silent

b = [1, 2]
for x in b.unshift(9); end
b.frobnicate          # ref: 'frobnicate' for Array[1|2|Dynamic|Integer]   port: silent
