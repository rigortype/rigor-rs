# frozen_string_literal: false
# Issue: rigor-rs#768 (https://github.com/rigortype/rigor-rs/issues/768)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   n = 1.to_i # Nominal[Integer] entry
#   x += 1 # ref: for Integer — port: silent

n = 1.to_i   # Nominal[Integer] entry
x = n
x += 1       # ref: for Integer — port: silent
