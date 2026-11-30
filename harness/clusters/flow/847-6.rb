# frozen_string_literal: false
# Issue: rigor-rs#847 (https://github.com/rigortype/rigor-rs/issues/847)
# Subcluster: F1d
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference silent; port adds foo_b (FP)

x = nil; if x&.!;      x.foo_a; else; x.foo_b; end
