# frozen_string_literal: false
# Issue: rigor-rs#841 (https://github.com/rigortype/rigor-rs/issues/841)
# Subcluster: F1b
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for 1`.
#   port: silent.

x = 1
while x < 10
  break
end
x.frob
