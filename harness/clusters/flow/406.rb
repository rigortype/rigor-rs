# frozen_string_literal: false
# Issue: rigor-rs#406 (https://github.com/rigortype/rigor-rs/issues/406)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for "s" | 1; port: silent

h = {a: 1}
h[:a] ||= "s"
while c
  if d
    h.default ||= 0
    break
  end
end
h[:a].frobnicate   # ref: for "s" | 1; port: silent
