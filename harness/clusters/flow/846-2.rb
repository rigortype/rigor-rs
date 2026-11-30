# frozen_string_literal: false
# Issue: rigor-rs#846 (https://github.com/rigortype/rigor-rs/issues/846)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for nil` (truthy edge narrows `x`'s entry binding to `nil`) + `foo_b for "q"` (falsey edge sees the write's binding).
#   port: silent.
#   reference: `foo_a for nil` + `foo_b for "q"`.
#   port: silent.

x = nil
if (x = "q")&.nil?
  x.foo_a
else
  x.foo_b
end
