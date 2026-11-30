# frozen_string_literal: false
# Issue: rigor-rs#752 (https://github.com/rigortype/rigor-rs/issues/752)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent (caps x, t widens); port: always-truthy@6:4

t = 1; x = 0
loop do
  if false; t = nil; end
  x = x + 1
  break if c
end
if t; y = 3; end   # reference: silent (caps x, t widens); port: always-truthy@6:4
