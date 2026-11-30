# frozen_string_literal: false
# Issue: rigor-rs#983 (https://github.com/rigortype/rigor-rs/issues/983)
# Subcluster: F1g
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | oracle | port (#978)
#   | `s = "abc".chomp; s *= 2; s.w` | `"abcabc"` | `String` |

s = "abc".chomp; s *= 2; s.w
