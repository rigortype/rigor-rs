# Issue: rigor-rs#920 (https://github.com/rigortype/rigor-rs/issues/920)
# Subcluster: Ka
# Row provenance: K4 finding (PR #1199) — control: a class declared in the rooted body shadows the core name for in-body reads
# Recorded reference/port tuples (K4 branch, oracle v0.4.8 pin):
#   reference: silent; port matches on K4; keying decl_ns by the reset prefix fired zz/bogus for String

module Outer
  class ::Rooted
    class String; def zz = 1; end
    def m = String.new.zz
    def n = String.new.bogus
  end
end
