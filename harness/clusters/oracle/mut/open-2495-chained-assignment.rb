# oracle-id: mut-soundness-matrix/open-2495-chained-assignment
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 2495
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = b = +""
a << "x"
puts "filled" if b.length > 0
dump_type(b.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
