# frozen_string_literal: false
# Issue: rigor-rs#845 (https://github.com/rigortype/rigor-rs/issues/845)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for nil` + `foo_b for 1`.
#   port: silent.
#   reference: `foo_a for 1` + `foo_b for 1` — `x&.nil?`'s truthy edge additionally narrows to the non-nil fragment (`apply_safe_nav_non_nil` replaces the slot with `non_nil(entry)`; on an exactly-nil entry it keeps `nil` rather than `Bot`).
#   port: silent.

x = [1, nil].sample
if x.nil?
  x.foo_a
else
  x.foo_b
end
