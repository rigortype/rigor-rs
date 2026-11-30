# frozen_string_literal: false
# Issue: rigor-rs#331 (https://github.com/rigortype/rigor-rs/issues/331)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   same-value ternary row: ref folds to `"b"`; port declines

v = c ? 1 : 1; "abc"[v].w
