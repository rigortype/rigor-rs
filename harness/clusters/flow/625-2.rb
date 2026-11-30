# frozen_string_literal: false
# Issue: rigor-rs#625 (https://github.com/rigortype/rigor-rs/issues/625)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for "ab"`; port: `for String`

f = "ab"
g = if c then s = f; +"x" else +"y" end
g << "c"
f.nope   # ref: `for "ab"`; port: `for String`
