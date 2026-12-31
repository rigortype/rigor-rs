# oracle-id: mut-soundness-matrix/floor-4016-nil-member-twin
# oracle-state: sound
# oracle-dumps: ["Array[Integer]"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = [nil, 2]
a.compact!
puts 1.fdiv(a.first)
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
