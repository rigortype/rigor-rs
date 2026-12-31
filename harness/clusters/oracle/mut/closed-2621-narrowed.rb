# oracle-id: mut-soundness-matrix/closed-2621-narrowed
# oracle-state: sound
# oracle-dumps: ["1"]
# oracle-from: 2608, 2621
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
a = [1, nil]
a.compact!
dump_type(a.first)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
