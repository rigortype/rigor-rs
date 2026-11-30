# Issue: rigor-rs#313 (https://github.com/rigortype/rigor-rs/issues/313)
# Subcluster: F1e
# Row provenance: curated row in issue body; minimal `h = {}` receiver binding required by the recorded indexed-write tuples
# Recorded reference/port tuples from the issue:
#   if (h[:a] += 1); end # ref: always-truthy port: silent

h = {}
if (h[:a] += 1); end              # ref: always-truthy    port: silent
