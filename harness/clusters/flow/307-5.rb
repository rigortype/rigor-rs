# frozen_string_literal: false
# Issue: rigor-rs#307 (https://github.com/rigortype/rigor-rs/issues/307)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = [n += 1, n += 1] # ref: elements type 1, 2 port: Dynamic

n = 0
x = [n += 1, n += 1]           # ref: elements type 1, 2     port: Dynamic
