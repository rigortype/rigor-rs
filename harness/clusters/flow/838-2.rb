# frozen_string_literal: false
# Issue: rigor-rs#838 (https://github.com/rigortype/rigor-rs/issues/838)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for "s"` + `foo_b for "s"` + `always-truthy` warning; port: warning only

x = "s"
if x.nil? || true
  x.foo_a
else
  x.foo_b
end
