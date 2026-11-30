# frozen_string_literal: false
# Issue: rigor-rs#316 (https://github.com/rigortype/rigor-rs/issues/316)
# Subcluster: F1f
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   [1].each { |x| o = 5; o.f } # entered — ref: 'f' for 5 (evaluates write) port: silent

o = { x: 1 }
[1].each { |x| o = 5; o.f }           # entered — ref: 'f' for 5 (evaluates write)   port: silent
