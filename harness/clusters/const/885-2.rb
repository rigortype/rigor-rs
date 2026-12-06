# Issue: rigor-rs#885 (https://github.com/rigortype/rigor-rs/issues/885)
# Subcluster: Ke
# Row provenance: second row of the issue's repro table, instantiated from the prose
#   ("same shape through include Collar (Collar defines Math::PI = 5)")
# Recorded reference/port tuples from the issue:
#   reference fires for 5; port (PR #876) fires for 3.141592653589793

module Collar; module Math; PI = 5; end; end
class Sub2
  include Collar
  Math::PI.bogus
end
