# Issue: rigor-rs#961 (https://github.com/rigortype/rigor-rs/issues/961)
# Subcluster: Kd
# Row provenance: the issue's external prepend-only owner probe
# Recorded reference/port tuples from the issue:
#   X.prepend(Mod) + class Y < X; K.bogus — reference call.undefined-method@3:16 for "s";
#     port silent

module Mod; K = "s"; end
X.prepend(Mod)
class Y < X; K.bogus; end
