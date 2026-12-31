# oracle-id: mut-soundness-matrix/rt-d2-unary-plus
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["\"ab\" | Dynamic[top]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
t = "ab".dup
u = +t
u << "c"
dump_type(t)
puts "same" if t == "ab"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
