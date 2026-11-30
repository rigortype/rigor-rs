# frozen_string_literal: false
# Issue: rigor-rs#408 (https://github.com/rigortype/rigor-rs/issues/408)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for "s" | 1; port: silent

def m(c)
  h = {a: 1}
  h[:a] ||= "s"
  h[:a].frobnicate   # ref: for "s" | 1; port: silent
end
