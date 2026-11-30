# frozen_string_literal: false
# Issue: rigor-rs#1027 (https://github.com/rigortype/rigor-rs/issues/1027)
# Subcluster: F1b
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = loop { break 5 }; x.w # ref: for 5 port: silent

x = loop { break 5 }; x.w         # ref: for 5        port: silent
