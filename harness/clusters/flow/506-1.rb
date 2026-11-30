# frozen_string_literal: false
# Issue: rigor-rs#506 (https://github.com/rigortype/rigor-rs/issues/506)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for { a: 1 } and for 1; port: silent

h = {a: 1}
h[:a] << 2
h.frob        # ref: for { a: 1 }; port: silent
h[:a].g       # ref: for 1;      port: silent
