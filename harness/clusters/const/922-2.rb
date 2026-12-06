# Issue: rigor-rs#922 (https://github.com/rigortype/rigor-rs/issues/922)
# Subcluster: Kb
# Row provenance: second row of the issue's probe table (same read one rung deeper)
# Recorded reference/port tuples from the issue:
#   class A::B; K = 9; end + B::K.bogus inside module A; class B
#     reference fires for 9; port fires for 9 (matches after PR #916)

class A::B
  K = 9
end
module A
  class B
    B::K.bogus
  end
end
