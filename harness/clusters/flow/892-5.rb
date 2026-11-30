# frozen_string_literal: false
# Issue: rigor-rs#892 (https://github.com/rigortype/rigor-rs/issues/892)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   v = h[:a] x = (!v || "s") x.zzz # ref: for "s" | true — port: silent

v = h[:a]
x = (!v || "s")
x.zzz        # ref: for "s" | true — port: silent
