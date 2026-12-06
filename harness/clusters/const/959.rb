# Issue: rigor-rs#959 (https://github.com/rigortype/rigor-rs/issues/959)
# Subcluster: Kd
# Row provenance: the issue's probe
# Recorded reference/port tuples from the issue:
#   D::K.bogus — reference call.undefined-method@11:6 for 7; port silent

module M; end
module Q
  K = 7
end
class C
  include M
  include Q
end
class D < C
end
D::K.bogus
