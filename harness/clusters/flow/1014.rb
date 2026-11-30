# frozen_string_literal: false
# Issue: rigor-rs#1014 (https://github.com/rigortype/rigor-rs/issues/1014)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `for "a" | "t"` — the block's write joins the arm scope.
#   port: silent — `bind_live_arm_stmts`'s straight-line replay does not evaluate block bodies (`bind_statement` no-ops on the call), so the write never lands in the arm env.

x = "a"; if true; (begin; raise; rescue; [1].each { x = "t" }; end); end; x.w
