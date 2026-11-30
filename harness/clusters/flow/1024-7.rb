# Issue: rigor-rs#1024 (https://github.com/rigortype/rigor-rs/issues/1024)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `undefined method 'w' for "s"`; port: silent (a coverage loss, the safe side)
#   C = String x = "b"; if rand > 0; x = "s"; else; x = "t"; C.exit; end; x.w # ref: for "s"

C = String
x = "b"; if rand > 0; x = "s"; else; x = "t"; C.exit; end; x.w          # ref: for "s"
