# Issue: rigor-rs#1074 (https://github.com/rigortype/rigor-rs/issues/1074) — epic-filed finding row (PR #1202, S11c)
# Subcluster: F1e
# Row provenance: S11c's mutation-content census withholds the evaluator
#   table for any file holding a retrying `begin` (see the gate in
#   `build_toplevel_check_flow`), because the evaluator's retry re-walk is
#   unbounded for an edge-moving arm — the 40-level fresh-arm file of
#   `coll_nested_retry_walk_budget_declines` times the ORACLE out at 90 s+
#   (probe: `budget_row4.rb` at pin bbea1bac), while identical-arm retry
#   converges linearly (oracle 0.56 s at depth 30). A SHALLOW retry with
#   mutation is inside the oracle's envelope, so this row is a port-side
#   coverage loss, not a shared bound.
# Recorded reference/port tuples (branch head of PR #1202):
#   reference: `call.undefined-method` `nope` for Array[1 | Dynamic[top] | Integer] (24:5)
#   port: `call.undefined-method` `nope` for Array (24:5)
# Covered by: unassigned (the evaluator retry re-walk budget is its own slice)

def m
  c = [1]
  begin
    c << 2
  rescue
    retry
  end
  c.nope
end
