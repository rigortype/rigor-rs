# frozen_string_literal: false
# Issue: rigor-rs#315 (https://github.com/rigortype/rigor-rs/issues/315)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: fires 'f' for 1 port: silent (o shadowed to Dynamic)

o = { x: 1 }
[1].each { |o| o.f }   # ref: fires 'f' for 1   port: silent (o shadowed to Dynamic)
