# frozen_string_literal: false
# Issue: rigor-rs#313 (https://github.com/rigortype/rigor-rs/issues/313)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   y = 1; h[:a] ||= y; h[:a].upcase # ref: 'for 1' port: silent

y = 1; h[:a] ||= y; h[:a].upcase  # ref: 'for 1'          port: silent
