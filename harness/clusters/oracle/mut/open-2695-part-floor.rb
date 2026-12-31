# oracle-id: mut-soundness-matrix/open-2695-part-floor
# oracle-state: stale(#2695)
# oracle-fires: call.undefined-method@4
# oracle-from: 2695
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
h = { k: [1] }
a = h[:k]
a << "s"
puts h[:k].last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
