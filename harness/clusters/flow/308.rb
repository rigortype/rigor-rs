# Issue: rigor-rs#308 (https://github.com/rigortype/rigor-rs/issues/308)
# Subcluster: F1c
# Row provenance: fence row in issue body; minimal `b = [1]` receiver binding required by the recorded `b.first` tuple
# Recorded reference/port tuples from the issue:
#   ref: 'upcase' for 1 port: silent
#   ref: 'upcase' for 1 port: silent

b = [1]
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
