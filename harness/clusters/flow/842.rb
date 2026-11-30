# frozen_string_literal: false
# Issue: rigor-rs#842 (https://github.com/rigortype/rigor-rs/issues/842)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_b for "s"`.
#   port: silent.

x = "s"
y = 1
if x.is_a?(Integer) && y
  x.foo_a
else
  x.foo_b
end
