# frozen_string_literal: false
# Issue: rigor-rs#628 (https://github.com/rigortype/rigor-rs/issues/628)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: silent (g floored)
#   port: `for 1` — FP

f = [1]
g = f
@a = [9]
(c ? f : (@a = [3])) << 2
g[0].nope    # ref: silent (g floored)
             # port: `for 1` — FP
