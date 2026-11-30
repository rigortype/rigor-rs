# Issue: rigor-rs#768 (https://github.com/rigortype/rigor-rs/issues/768)
# Subcluster: F1g
# Row provenance: curated row in issue body; minimal `y`/`y.w` witness added because the issue records the op-write result type without a diagnostic read
# Recorded reference/port tuples from the issue:
#   x <<= 20000 # ref: for String — port: silent

x = "a"
y = (x <<= 20000)  # ref: for String — port: silent
y.w
