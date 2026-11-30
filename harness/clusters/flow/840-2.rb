# frozen_string_literal: false
# Issue: rigor-rs#840 (https://github.com/rigortype/rigor-rs/issues/840)
# Subcluster: F1d
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for 1`; port silent on foo_a

x = 1 < rand ? 1 : nil   # Integer | nil carrier
if x&.is_a?(Integer)
  x.foo_a
else
  x.foo_b
end
