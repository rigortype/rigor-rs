# Issue: rigor-rs#307 (https://github.com/rigortype/rigor-rs/issues/307)
# Subcluster: F1g
# Row provenance: curated row in issue body; minimal `x = 0` binding required by the recorded `for 2` tuple
# Recorded reference/port tuples from the issue:
#   puts(x += 1, x += 1, x.upcase) # ref: 'upcase' for 2 port: silent

n = 0
x = 0
puts(x += 1, x += 1, x.upcase) # ref: 'upcase' for 2         port: silent
