# Issue: rigor-rs#307 (https://github.com/rigortype/rigor-rs/issues/307)
# Subcluster: F1g
# Row provenance: curated row in issue body; added `x[0].w` and `x[1].w` to witness both recorded element types
# Recorded reference/port tuples from the issue:
#   x = [n += 1, n += 1] # ref: elements type 1, 2 port: Dynamic

n = 0
x = [n += 1, n += 1]           # ref: elements type 1, 2     port: Dynamic
x[0].w
x[1].w
