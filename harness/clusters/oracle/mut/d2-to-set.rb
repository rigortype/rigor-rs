# oracle-id: mut-soundness-matrix/d2-to-set
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 3540
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
require "set"
def to_set_alias
  s = Set[1]
  t = s.to_set
  t << "s"
  dump_type(s.size)
  s.include?("s") ? "s is in" : "s is not in"
end
puts to_set_alias
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
