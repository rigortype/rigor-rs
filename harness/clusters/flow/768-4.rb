# Issue: rigor-rs#768 (https://github.com/rigortype/rigor-rs/issues/768)
# Subcluster: F1g
# Row provenance: curated row in issue body; minimal `y`/`y.w` witness added because the issue records the op-write result type without a diagnostic read
# Recorded reference/port tuples from the issue:
#   x += [2] # ref: for Array[…] — port: silent

x = [1]
y = (x += [2])  # ref: for Array[…] — port: silent
y.w
