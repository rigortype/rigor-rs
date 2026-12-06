# Issue: rigor-rs#922 (https://github.com/rigortype/rigor-rs/issues/922)
# Subcluster: Kb
# Row provenance: first row of the issue's probe table (relative read inside module A)
# Recorded reference/port tuples from the issue:
#   class A::B; K = 9; end + B::K.bogus inside module A
#     reference fires for 9; port silent

class A::B
  K = 9
end
module A
  B::K.bogus
end
