# Issue: rigor-rs#200 (https://github.com/rigortype/rigor-rs/issues/200)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   A `case … in` clause binds its pattern variables on the reference — the port stays silent.
#   Still a coverage gap: `case [1]; in [w]; w.frob; end` fires `frob for 1` @3:5 on the reference, and the port is silent.
#   **Measure first (AGENTS.md → *Measure before you build*).** This is a coverage gap: the port is silent where the reference fires, so no FP is at stake.

case [1]
in [w]
  w.frob
end
