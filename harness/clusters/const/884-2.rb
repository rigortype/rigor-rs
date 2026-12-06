# Issue: rigor-rs#884 (https://github.com/rigortype/rigor-rs/issues/884)
# Subcluster: Ke
# Row provenance: the issue's contrast row (wildcard head control)
# Recorded reference/port tuples from the issue:
#   k::Math::PI = 5; Math::PI.bogus — both engines fold to 3.141592653589793 (identical)

k::Math::PI = 5
Math::PI.bogus
