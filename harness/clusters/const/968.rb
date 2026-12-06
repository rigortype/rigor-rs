# Issue: rigor-rs#968 (https://github.com/rigortype/rigor-rs/issues/968)
# Subcluster: Ka
# Row provenance: the issue's reproducer
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@10:17 (S2 < Y only); port master 565b9b1e:
#     call.undefined-method@9:20 FP at S1 < C::Y and misses @10:17; the variant list
#     (class X / class N::Z / class self::D / class ::Z header) shows the same FP

module M; K = "s"; end
class C; class Y; end; end
class Y; end
class C
  class ::Y
    include M
  end
end
class S1 < C::Y; K.bogus; end
class S2 < Y; K.bogus; end
