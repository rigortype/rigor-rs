# oracle-id: mut-soundness-matrix/open-2702-ivar-holder
# oracle-state: stale(#2702)
# oracle-fires: call.undefined-method@4
# oracle-from: 2702
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
x = [1]
@y = x
x << "s"
puts @y.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
