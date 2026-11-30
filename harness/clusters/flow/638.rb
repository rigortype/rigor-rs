# frozen_string_literal: false
# Issue: rigor-rs#638 (https://github.com/rigortype/rigor-rs/issues/638)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: always-truthy@7:6; port: silent

def f(c)
  t = 1; x = 0
  while c
    if false; t = nil; end
    x |= 1
  end
  if t; y = 3; end   # reference: always-truthy@7:6; port: silent
end
