# frozen_string_literal: false
# Issue: rigor-rs#838 (https://github.com/rigortype/rigor-rs/issues/838)
# Subcluster: F1c
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for nil` AND `foo_b for nil` — `(x)` declines the `nil?` subject gate (`analyse_nil_predicate`'s `receiver_slot` answers nil for the `ParenthesesNode`), so the falsey edge scope keeps `nil`.
#   port: `foo_a for nil` only — `expr_scalar` cannot pin `[nil].first` (no array `Scalar`), so `dead.folded` never records the arm; `type_of` answers `Constant[Bool(true)]` and `typed_only_dead_arms` declines the else hull.
#   reference: `foo_a for "s"` + `foo_b for "s"` + `always-truthy` warning.
#   port: warning only. (`expr

x = [nil].first
if (x)&.nil?
  x.foo_a
else
  x.foo_b
end
