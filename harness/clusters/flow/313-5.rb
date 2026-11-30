# Issue: rigor-rs#313 (https://github.com/rigortype/rigor-rs/issues/313)
# Subcluster: F1e
# Row provenance: curated row in issue body; minimal `h = {a: 0}` receiver binding required by the recorded compound-write truthiness tuple
# Recorded reference/port tuples from the issue:
#   if (h[:a] += 1); end # ref: always-truthy port: silent

h = {a: 0}
if (h[:a] += 1); end              # ref: always-truthy    port: silent
