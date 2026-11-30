# frozen_string_literal: false
# Issue: rigor-rs#983 (https://github.com/rigortype/rigor-rs/issues/983)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   #983 F3: oracle silent; port fires `for String`

s = "abc".slice!(0); s += nil; s.w
