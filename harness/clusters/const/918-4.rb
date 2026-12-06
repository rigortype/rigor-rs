# Issue: rigor-rs#918 (https://github.com/rigortype/rigor-rs/issues/918)
# Subcluster: Kb
# Row provenance: fourth row of the issue's probe table (deep-spelling drift)
# Recorded reference/port tuples from the issue:
#   toplevel K = 5 + module A; class B; K = 9; ::K.bogus
#     reference fires for 5; port fires for 9 (pre-existing drift)

K = 5
module A
  class B
    K = 9
    ::K.bogus
  end
end
