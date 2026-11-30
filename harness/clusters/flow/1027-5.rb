# frozen_string_literal: false
# Issue: rigor-rs#1027 (https://github.com/rigortype/rigor-rs/issues/1027)
# Subcluster: F1b
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = Kernel.raise { break }; x.w # ref: for nil port: silent

x = Kernel.raise { break }; x.w   # ref: for nil      port: silent
