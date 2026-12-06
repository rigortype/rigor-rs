# Issue: rigor-rs#883 (https://github.com/rigortype/rigor-rs/issues/883)
# Subcluster: Ke
# Row provenance: third row of the issue's repro table
# Recorded reference/port tuples from the issue:
#   module Float; class INFINITY; end; end; Float::INFINITY.bogus — reference silent;
#     port (PR #876) call.undefined-method for Infinity

module Float; class INFINITY; end; end
Float::INFINITY.bogus
