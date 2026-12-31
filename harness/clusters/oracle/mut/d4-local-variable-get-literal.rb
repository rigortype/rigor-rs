# oracle-id: mut-soundness-matrix/d4-local-variable-get-literal
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 3578
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def via_get
  a = [1]
  binding.local_variable_get(:a) << "s"
  a.last.bytesize
  dump_type(a.dup)
end
p via_get
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
