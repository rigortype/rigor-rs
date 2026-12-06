# Issue: rigor-rs#885 (https://github.com/rigortype/rigor-rs/issues/885)
# Subcluster: Ke
# Row provenance: first row of the issue's repro table (ancestor-owned namespace)
# Recorded reference/port tuples from the issue:
#   module Base; module Math; PI = 5; end; end; class Sub < Base; Math::PI.bogus; end
#     reference fires for 5; port (PR #876) fires for 3.141592653589793

module Base; module Math; PI = 5; end; end
class Sub < Base; Math::PI.bogus; end
