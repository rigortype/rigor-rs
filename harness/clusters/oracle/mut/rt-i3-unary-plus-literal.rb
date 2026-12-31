# oracle-id: mut-soundness-matrix/rt-i3-unary-plus-literal
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
s = "ab"
u = +s
u << "c"
dump_type(u.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
