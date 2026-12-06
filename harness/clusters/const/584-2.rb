# Issue: rigor-rs#584 (https://github.com/rigortype/rigor-rs/issues/584)
# Subcluster: Kc
# probe-project: 584-2
# Row provenance: part 2 (sig-only nested class) of the issue's probe
# Recorded reference/port tuples from the issue:
#   module A; T.one.upcase — reference silent; #574 upcase for Integer; master upcase for nil
#   module A; T.one.zork   — reference zork for String; #574 zork for Integer; master zork for nil.
#   The toplevel T body returns 0 rather than nil so the sig Integer matches and no
#   unrelated def.return-type-mismatch warning enters the row.

class T
  def self.one = 0
end
module A
  T.one.upcase
  T.one.zork
end
