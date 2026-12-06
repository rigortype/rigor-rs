# Issue: rigor-rs#920 (https://github.com/rigortype/rigor-rs/issues/920)
# Subcluster: Ka
# Row provenance: K4 finding (PR #1199) — pre-existing FP: K filed under the peeled Outer::Rooted::K answers a lexical Outer::Rooted read
# Recorded reference/port tuples (K4 branch, oracle v0.4.8 pin):
#   reference: bogus4 only; port (master and K4): bogus3 FP, misses bogus4

module Outer
  class ::Rooted
    K = "s"
  end
  class Rooted
    def m = K.bogus3
  end
end
class Rooted
  def n = K.upcase
  def o = K.bogus4
end
