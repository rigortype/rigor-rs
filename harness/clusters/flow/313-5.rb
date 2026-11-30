# frozen_string_literal: false
# Issue: rigor-rs#313 (https://github.com/rigortype/rigor-rs/issues/313)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   if (h[:a] += 1); end # ref: always-truthy port: silent

if (h[:a] += 1); end              # ref: always-truthy    port: silent
