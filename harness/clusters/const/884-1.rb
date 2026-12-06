# Issue: rigor-rs#884 (https://github.com/rigortype/rigor-rs/issues/884)
# Subcluster: Ke
# Row provenance: first row of the issue's repro table
# Recorded reference/port tuples from the issue:
#   self::Math::PI = 5; Math::PI.bogus — reference fires for 5;
#     port (PR #876) fires for 3.141592653589793

self::Math::PI = 5
Math::PI.bogus
