# oracle-id: mut-soundness-matrix/open-2634-remover-callee-precision
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 2634
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def purge(h, k) = h.delete(k)
h = { a: "x", b: "y" }
purge(h, :a)
dump_type(h[:b])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
