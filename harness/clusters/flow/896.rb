# frozen_string_literal: false
# Issue: rigor-rs#896 (https://github.com/rigortype/rigor-rs/issues/896)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `flow.dead-assignment` on the `x` write. Port: silent. (`def m; begin; x = 5; rescue; end; end` proves it is the reachability/side-effecting-write gate, not the raised call — pre-existing on master, unmasked when #877's `AlwaysRaisesShield` removed the port's always-raises FP on the same line.)
#   Reference: `reference/rigor/lib/rigor/analysis/check_rules/` — the dead-assignment rule's statement traversal through `begin`/`rescue`.

def m
  begin
    x = 5 / 0
  rescue
  end
end
