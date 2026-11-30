# frozen_string_literal: false
# Issue: rigor-rs#782 (https://github.com/rigortype/rigor-rs/issues/782)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: \`for Array[1 | 2]\` (the loop seam's own no-floor join)
#   port: silent
#   ref: \`for Hash[:b | Symbol, 1 | Integer]\`
#   port: silent

h = {a: 1}
while c
  h[:b] = 2
end
h.frobnicate_zzz
