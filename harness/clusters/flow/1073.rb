# frozen_string_literal: false
# Issue: rigor-rs#1073 (https://github.com/rigortype/rigor-rs/issues/1073)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `undefined method 'w' for "a"` — the callee return is `bot`, so the rescue arm terminates.
#   port: `undefined method 'w' for "a" | "e"` — the arm stays live.

x = "a"; def g(a); [a][0]; end; begin; raise; rescue; x = "e"; g(raise); end; x.w
