# frozen_string_literal: false
# Issue: rigor-rs#767 (https://github.com/rigortype/rigor-rs/issues/767)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x.zz # ref: for 4 — port: silent

x = 1
until done
  x += 3
  x.zz   # ref: for 4 — port: silent
end
