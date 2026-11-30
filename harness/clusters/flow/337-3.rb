# frozen_string_literal: false
# Issue: rigor-rs#337 (https://github.com/rigortype/rigor-rs/issues/337)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref fires; port silent

b = ["x"]
begin
  b.unshift(2)
rescue
  nil
end
b.push("y")
b.frobnicate   # ref fires; port silent
