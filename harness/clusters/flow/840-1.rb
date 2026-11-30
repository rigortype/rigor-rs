# frozen_string_literal: false
# Issue: rigor-rs#840 (https://github.com/rigortype/rigor-rs/issues/840)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for 1`.
#   port: silent.
#   reference: `foo_a for 1` (truthy) and `foo_b` per its own narrowing.
#   port: silent on `foo_a`.

x = [1, nil].sample
if x&.is_a?(Integer)
  x.foo_a
end
