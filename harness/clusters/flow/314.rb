# frozen_string_literal: false
# Issue: rigor-rs#314 (https://github.com/rigortype/rigor-rs/issues/314)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: 'upcase' for 1 port: silent — condition's widening leaks into the case join

h = {a: 0}
case rand
when (h[:a] += 1)
end
h[:a].upcase   # ref: 'upcase' for 1   port: silent — condition's widening leaks into the case join
