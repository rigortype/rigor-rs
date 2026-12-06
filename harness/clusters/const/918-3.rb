# Issue: rigor-rs#918 (https://github.com/rigortype/rigor-rs/issues/918)
# Subcluster: Kb
# Row provenance: third row of the issue's probe table (compact-header drift)
# Recorded reference/port tuples from the issue:
#   toplevel K = 5 + class A::B; K = 9 + ::K.bogus inside module A; class B
#     reference fires for 5; port fires for 9 (same-key message drift, introduced for compact)

K = 5
class A::B
  K = 9
end
module A
  class B
    ::K.bogus
  end
end
