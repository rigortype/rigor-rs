# frozen_string_literal: false
# Issue: rigor-rs#710 (https://github.com/rigortype/rigor-rs/issues/710)
# Subcluster: F1d
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference fires only in `else`; port fires in the `in` body and after the case

x = 1; case x; in NoSuchZz; x.foo_a; else; x.foo_b; end
