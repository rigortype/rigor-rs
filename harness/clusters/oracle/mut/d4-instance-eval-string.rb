# oracle-id: mut-soundness-matrix/d4-instance-eval-string
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3578
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def via_instance_eval
  a = [1]
  instance_eval("a << 's'")
  a.last.bytesize
  dump_type(a.dup)
end
p via_instance_eval
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
