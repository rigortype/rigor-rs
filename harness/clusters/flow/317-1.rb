# frozen_string_literal: false
# Issue: rigor-rs#317 (https://github.com/rigortype/rigor-rs/issues/317)
# Subcluster: F1f
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   show([1, 2].map { |o| o.f if o.is_a?(String) }) # ref: 'f' for String port: silent

o = { x: 1 }
show([1, 2].map { |o| o.f if o.is_a?(String) })   # ref: 'f' for String   port: silent
