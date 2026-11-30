# frozen_string_literal: false
# Issue: rigor-rs#983 (https://github.com/rigortype/rigor-rs/issues/983)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   backslash-continuation row: oracle silent; port `for String`

s = "abc"
s += "x " \
  "y"
s.w
