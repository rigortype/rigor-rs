# Issue: rigor-rs#945 (https://github.com/rigortype/rigor-rs/issues/945)
# Subcluster: Kd
# Row provenance: the issue's mixin-cycle probe
# Recorded reference/port tuples from the issue:
#   reference silent (chain [C, A, B, Base] hits B::K's write-stop);
#     port fires call.undefined-method for 1 (failed chain -> master [A, Base, B])

module A; include B; end
module B
  K = $x
  include A
end
class Base; K = 1; end
class C < Base
  include A
  K.bogus
end
