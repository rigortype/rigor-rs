# Issue: rigor-rs#1074 (https://github.com/rigortype/rigor-rs/issues/1074) — epic-filed finding row (PR #1196 review round 2)
# Subcluster: F1e
# Row provenance: round-2 Approved verdict, finding 7. A method-body (or
#   class/module-body) indexed `||=` keeps its record in the reference — the
#   fresh-scope body evaluates straight-line — while the port's replay does
#   not serve it there. Diverges with no constant path involved, so it is not
#   a K1 interaction.
# Recorded reference/port tuples (master a188df91 and PR #1196 head):
#   reference: `call.undefined-method` `nope` for "s"; port: silent

def m
  h = {}
  h[:a] ||= "s"
  h[:a].nope
end
m
