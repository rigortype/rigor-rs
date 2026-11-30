# frozen_string_literal: false
# Issue: rigor-rs#1018 (https://github.com/rigortype/rigor-rs/issues/1018)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `for "a" | "b"` — `z` reads the joined `x`.
#   port: silent — `x` was stale-widened to `untyped` before the ensure replay.

x = "a"; z = "z"; if true; (begin; x = "b"; raise; rescue; nil; ensure; z = x; end); end; z.w
