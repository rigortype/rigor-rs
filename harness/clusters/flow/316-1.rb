# frozen_string_literal: false
# Issue: rigor-rs#316 (https://github.com/rigortype/rigor-rs/issues/316)
# Subcluster: F1f
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   show([1, 2].map { |x| o = 5; o.f }) # unentered — ref: 'f' for { x: 1 } port: silent

o = { x: 1 }
show([1, 2].map { |x| o = 5; o.f })   # unentered — ref: 'f' for { x: 1 }   port: silent
