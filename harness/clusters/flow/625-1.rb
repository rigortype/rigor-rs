# frozen_string_literal: false
# Issue: rigor-rs#625 (https://github.com/rigortype/rigor-rs/issues/625)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for 0` (c is the ternary's PREDICATE, not a branch)
#   port: silent — g-c over-linked, c floored

c = [0]
f = [1]
h = [2]
g = (c ? f : h) rescue nil
g << 2
c[0].nope   # ref: `for 0` (c is the ternary's PREDICATE, not a branch)
            # port: silent — g-c over-linked, c floored
