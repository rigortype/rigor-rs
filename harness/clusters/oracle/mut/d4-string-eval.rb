# oracle-id: mut-soundness-matrix/d4-string-eval
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3578
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def via_eval
  a = [1]
  eval("a << 's'")
  a.last.bytesize
  dump_type(a.dup)
end
p via_eval
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
