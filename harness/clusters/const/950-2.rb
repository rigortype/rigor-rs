# Issue: rigor-rs#950 (https://github.com/rigortype/rigor-rs/issues/950)
# Subcluster: Kd
# Row provenance: part 2 (constant written under the meta-new class) of the issue's probe
# Recorded reference/port tuples from the issue:
#   K2::X = 1 under class C < K2; X.bogus — reference fires for 1; port silent
#   self::Q = 1 under class C3 < K3; Q.bogus  — reference fires for 1; port silent

K2 = Class.new {}; K2::X = 1; class C < K2; X.bogus; end
K3 = Class.new { self::Q = 1 }; class C3 < K3; Q.bogus; end
