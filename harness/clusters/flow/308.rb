# frozen_string_literal: false
# Issue: rigor-rs#308 (https://github.com/rigortype/rigor-rs/issues/308)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: 'upcase' for 1 port: silent
#   ref: 'upcase' for 1 port: silent

case c
when true  then b.unshift("s")
when false then b.first.upcase   # ref: 'upcase' for 1   port: silent
end

begin
  b.unshift("s")
  raise
rescue
  b.first.upcase                 # ref: 'upcase' for 1   port: silent
end
