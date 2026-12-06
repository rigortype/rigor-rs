# Issue: rigor-rs#920 (https://github.com/rigortype/rigor-rs/issues/920)
# Subcluster: Ka
# Row provenance: K4 finding (PR #1199) — control: an in-body read keeps the Outer rung (Module.nesting [Rooted, Outer])
# Recorded reference/port tuples (K4 branch, oracle v0.4.8 pin):
#   reference: bogus for "s"; port matches on K4; a read-chain reset fired upcase/bogus for 1

X = 1
module Outer
  X = "s"
  class ::Rooted
    def m = X.upcase
    def n = X.bogus
  end
end
