# Issue: rigor-rs#918 (https://github.com/rigortype/rigor-rs/issues/918)
# Subcluster: Kb
# Row provenance: second row of the issue's probe table (deep-spelling twin FP)
# Recorded reference/port tuples from the issue:
#   module A; class B; K = 9; ::K.bogus — reference silent; port fires for 9

module A
  class B
    K = 9
    ::K.bogus
  end
end
