# Issue: rigor-rs#768 (https://github.com/rigortype/rigor-rs/issues/768)
# Subcluster: F1g
# Row provenance: curated row in issue body; minimal `y`/`y.w` witness added because the issue records the op-write result type without a diagnostic read
# Recorded reference/port tuples from the issue:
#   n = 1.to_i # Nominal[Integer] entry
#   x += 1 # ref: for Integer — port: silent

n = 1.to_i   # Nominal[Integer] entry
x = n
y = (x += 1)  # ref: for Integer — port: silent
y.w
