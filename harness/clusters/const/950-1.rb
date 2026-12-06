# Issue: rigor-rs#950 (https://github.com/rigortype/rigor-rs/issues/950)
# Subcluster: Kd
# Row provenance: part 1 (include inside the meta-new block) of the issue's probe
# Recorded reference/port tuples from the issue:
#   class C < K2 — reference fires for 7; port silent
#   class C2; include K2 — reference fires for 7; port silent

module M; K = 7; end
K2 = Class.new { include M }
class C < K2; K.bogus; end
class C2; include K2; K.bogus; end
