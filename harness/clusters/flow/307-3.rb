# frozen_string_literal: false
# Issue: rigor-rs#307 (https://github.com/rigortype/rigor-rs/issues/307)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   puts(n = nil, n.upcase) # ref: 'upcase' for nil port: silent

n = 0
puts(n = nil, n.upcase)        # ref: 'upcase' for nil       port: silent
