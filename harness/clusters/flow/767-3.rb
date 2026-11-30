# frozen_string_literal: false
# Issue: rigor-rs#767 (https://github.com/rigortype/rigor-rs/issues/767)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x.zz # ref: for 4 — port: silent

[1].each do |i|
  x = 1
  x += 3
  x.zz   # ref: for 4 — port: silent
end
