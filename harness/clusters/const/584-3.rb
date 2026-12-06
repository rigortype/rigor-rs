# Issue: rigor-rs#584 (https://github.com/rigortype/rigor-rs/issues/584)
# Subcluster: Kc
# Row provenance: part 3 (tier-4c fold keys by the spelled name) of the issue's probe
# Recorded reference/port tuples from the issue:
#   module A; def f(k) = k::T.two.zork — reference silent; port fires zork for nil
#     (T.two has no sig and a nil body)

class T
  def self.two = nil
end
module A
  def f(k) = k::T.two.zork
end
