# Issue: rigor-rs#918 (https://github.com/rigortype/rigor-rs/issues/918)
# Subcluster: Kb
# Row provenance: first row of the issue's probe table (compact header FP)
# Recorded reference/port tuples from the issue:
#   class A::B; K = 9; end + module A; class B; ::K.bogus
#     reference silent; port fires for 9 (introduced by PR #916's widening)

class A::B
  K = 9
end
module A
  class B
    ::K.bogus
  end
end
