# Issue: rigor-rs#883 (https://github.com/rigortype/rigor-rs/issues/883)
# Subcluster: Ke
# Row provenance: first row of the issue's repro table
# Recorded reference/port tuples from the issue:
#   class Math::PI; end; Math::PI.bogus — reference silent;
#     port (PR #876) call.undefined-method for 3.141592653589793

class Math::PI; end
Math::PI.bogus
