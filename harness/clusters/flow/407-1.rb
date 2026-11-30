# frozen_string_literal: false
# Issue: rigor-rs#407 (https://github.com/rigortype/rigor-rs/issues/407)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for "s" | 1 | String; port: silent

h = {a: 1}
h[:a] ||= "s"
while c
  next (h[:a] << 2)
end
h[:a].frobnicate   # ref: for "s" | 1 | String; port: silent
