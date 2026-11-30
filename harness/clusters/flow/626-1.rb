# frozen_string_literal: false
# Issue: rigor-rs#626 (https://github.com/rigortype/rigor-rs/issues/626)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for 1` — the lambda body's writes are deferred
#   port: silent — the g-f link inside the lambda propagates

f = [1]
-> { g = (f rescue nil); g << 2 }
f[0].nope   # ref: `for 1` — the lambda body's writes are deferred
            # port: silent — the g-f link inside the lambda propagates
