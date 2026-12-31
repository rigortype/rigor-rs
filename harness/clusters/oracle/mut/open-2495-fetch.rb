# oracle-id: mut-soundness-matrix/open-2495-fetch
# oracle-state: stale(#2495)
# oracle-fires: flow.always-truthy-condition@3
# oracle-from: 2495
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
h = { k: +"" }
h.fetch(:k) << "x"
puts "filled" if h[:k].length > 0
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
