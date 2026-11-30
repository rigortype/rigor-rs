# frozen_string_literal: false
# Issue: rigor-rs#768 (https://github.com/rigortype/rigor-rs/issues/768)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x += [2] # ref: for Array[…] — port: silent

x = [1]
x += [2]     # ref: for Array[…] — port: silent
