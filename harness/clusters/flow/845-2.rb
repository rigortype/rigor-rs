# frozen_string_literal: false
# Issue: rigor-rs#845 (https://github.com/rigortype/rigor-rs/issues/845)
# Subcluster: F1d
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for 1` + `foo_b for 1`; port silent

x = [1, nil].sample
if x&.nil?
  x.foo_a
else
  x.foo_b
end
