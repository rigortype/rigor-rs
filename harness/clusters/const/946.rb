# Issue: rigor-rs#946 (https://github.com/rigortype/rigor-rs/issues/946)
# Subcluster: Kd
# Row provenance: the issue's compact-header superclass probe
# Recorded reference/port tuples from the issue:
#   class M::Sub < Base — reference fires for "b" (header-nesting resolution finds
#     the top-level Base); port fires for "mb" (peel M::Sub -> M::Base)

module M; class Base; K = "mb"; end; end
class Base; K = "b"; end
class M::Sub < Base; K.bogus; end
