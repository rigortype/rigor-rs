# oracle-id: mut-soundness-matrix/open-2703-to-a
# oracle-state: stale(#2703)
# oracle-fires: call.undefined-method@3
# oracle-from: 2703
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = [1]
a.to_a << "s"
puts a.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
