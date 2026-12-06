# Issue: rigor-rs#920 (https://github.com/rigortype/rigor-rs/issues/920)
# Subcluster: Ka
# Row provenance: K4 finding (PR #1199) — control for the K5 const-census flip: an in-body read must find Rooted::K, not the outer K = 1
# Recorded reference/port tuples (K4 branch, oracle v0.4.8 pin):
#   reference: bogus for "s"; port matches on K4 (const switch OFF); the write-only reset fired upcase/bogus for 1

K = 1
module Outer
  class ::Rooted
    K = "s"
    def m = K.upcase
    def n = K.bogus
  end
end
