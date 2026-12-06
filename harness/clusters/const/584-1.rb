# Issue: rigor-rs#584 (https://github.com/rigortype/rigor-rs/issues/584)
# Subcluster: Kc
# probe-project: 584-1
# Row provenance: part 1 (compact nesting) of the issue's probe, with the sig/ and
#   source the issue spells out (the A::T body returns 0, see below); the read is the
#   issue's 10:17 T.one.upcase row
# Recorded reference/port tuples from the issue:
#   class A::B; def g = T.one.upcase — reference silent; #574 head upcase for Integer;
#     master 088f954 silent (with def h = T.one.zork reference zork for String,
#     #574 zork for Integer, master zork for nil). The A::T body returns 0 rather
#     than the issue literal nil so the sig Integer matches and no unrelated
#     def.return-type-mismatch warning enters the row.

class T
  def self.one = "s"
end
module A
  class T
    def self.one = 0
  end
end
class A::B
  def g = T.one.upcase
end
