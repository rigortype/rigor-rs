# frozen_string_literal: false
# Issue: rigor-rs#917 (https://github.com/rigortype/rigor-rs/issues/917)
# Subcluster: F1b
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   @x = "s" while c @x = foo end @x.bit_length # ref: silent — port: for "s" (FP)

@x = "s"
while c
  @x = foo
end
@x.bit_length   # ref: silent — port: for "s" (FP)
