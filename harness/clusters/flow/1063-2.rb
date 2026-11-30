# frozen_string_literal: false
# Issue: rigor-rs#1063 (https://github.com/rigortype/rigor-rs/issues/1063)
# Subcluster: F1b
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `r=1..3.5; x="a"; if rand > 0; for x in r; end; end; x.w` | `undefined method 'w' for "a" \| Integer` | silent |

r=1..3.5; x="a"; if rand > 0; for x in r; end; end; x.w
