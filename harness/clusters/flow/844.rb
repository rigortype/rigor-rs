# frozen_string_literal: false
# Issue: rigor-rs#844 (https://github.com/rigortype/rigor-rs/issues/844)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for bool`.
#   port: silent.

x = "s"
y = x.is_a?(Integer)
y.frob
