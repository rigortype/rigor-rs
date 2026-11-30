# frozen_string_literal: false
# Issue: rigor-rs#843 (https://github.com/rigortype/rigor-rs/issues/843)
# Subcluster: F1c
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for "q"` + `always-truthy` warning.
#   port: warning only.

x = "s"
if x = "q"
  x.foo_a
else
  x.foo_b
end
