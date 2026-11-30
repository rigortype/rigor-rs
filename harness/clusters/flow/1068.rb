# frozen_string_literal: false
# Issue: rigor-rs#1068 (https://github.com/rigortype/rigor-rs/issues/1068)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference:
#   Port:

h = {}
h[:a], z = 1
if z == 1
  1.foo
else
  z.foo
end
