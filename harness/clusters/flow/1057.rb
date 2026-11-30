# frozen_string_literal: false
# Issue: rigor-rs#1057 (https://github.com/rigortype/rigor-rs/issues/1057)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `undefined method 'even?' for "a" | "s"`
#   port: silent (over-joins `1`); `x.w` drifts at the same key (`"a" | "s" | 1` vs `"a" | "s"`)
#   Port: `stmt_terminates` / the loop-overlay arm walk in `crates/rigor-infer/src/flow_eval.rs` + `class_narrowing.rs`. Reference: `branch_terminates?`'s handling of `RedoNode` (`statement_evaluator.rb`) — probe what the oracle does for redo in non-loop ifs before fixing; the right shape may be a redo-specific drop rule rather than the next/break one.

x = "a"; while rand > 0; if rand > 1; x = "s"; else; x = 1; redo; end; end; x.even?
