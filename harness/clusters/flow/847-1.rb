# frozen_string_literal: false
# Issue: rigor-rs#847 (https://github.com/rigortype/rigor-rs/issues/847)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_b for nil` (exit edge).
#   port: adds `foo_a for nil` inside the loop body (**FP**).
#   reference: silent on `foo_a`; `foo_b for nil`.
#   port: adds `foo_b` where reference is silent. (`until` exit edge.)
#   reference: silent.
#   port: adds `foo_a` (**FP**).

x = nil; while x&.nil?; x.foo_a; break; end; x.foo_b
