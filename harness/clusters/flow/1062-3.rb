# frozen_string_literal: false
# Issue: rigor-rs#1062 (https://github.com/rigortype/rigor-rs/issues/1062)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `h={k:1}; h.default='s'; x="a"; if rand > 0; for x in h.each_value; end; end; x.w` | silent | `undefined method 'w' for "a" \| 1` |

h={k:1}; h.default='s'; x="a"; if rand > 0; for x in h.each_value; end; end; x.w
