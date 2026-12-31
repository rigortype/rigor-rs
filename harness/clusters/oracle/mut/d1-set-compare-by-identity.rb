# oracle-id: mut-soundness-matrix/d1-set-compare-by-identity
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 3539
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
require "set"
s = Set["a"]
s.compare_by_identity
dump_type(s.size)
puts "in" if s.include?("a")
puts "out" unless s.include?("a")
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
