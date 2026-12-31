# oracle-id: mut-soundness-matrix/d4-local-variable-set-computed
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3578
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def via_set
  a = [1]
  name = %i[a].first
  binding.local_variable_set(name, [1, "s"])
  a.last.bytesize
  dump_type(a.dup)
end
p via_set
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
