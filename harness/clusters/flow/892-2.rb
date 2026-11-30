# frozen_string_literal: false
# Issue: rigor-rs#892 (https://github.com/rigortype/rigor-rs/issues/892)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = 3.between?(1, 5) || "s" x.zzz # ref: for "s" | true — port: silent

x = 3.between?(1, 5) || "s"
x.zzz        # ref: for "s" | true — port: silent
