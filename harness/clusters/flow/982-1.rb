# frozen_string_literal: false
# Issue: rigor-rs#982 (https://github.com/rigortype/rigor-rs/issues/982)
# Subcluster: F1g
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | oracle | port (#978) | master
#   | `s = "abc"; if c; s = nil; s += nil; end; s.w` | silent | `for "abc" \| String` (**FP**) | silent |

s = "abc"; if c; s = nil; s += nil; end; s.w
