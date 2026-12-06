# Issue: rigor-rs#883 (https://github.com/rigortype/rigor-rs/issues/883)
# Subcluster: Ke
# Row provenance: second row of the issue's repro table
# Recorded reference/port tuples from the issue:
#   module Math; class PI; end; end; Math::PI.bogus — reference silent;
#     port (PR #876) call.undefined-method for 3.141592653589793

module Math; class PI; end; end
Math::PI.bogus
