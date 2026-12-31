# oracle-id: mut-soundness-matrix/open-3630-two-call-results
# oracle-state: stale(#3630)
# oracle-fires: call.undefined-method@7
# oracle-from: 3630
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def twice(x, y)
  y << "s"
  x.last
end
LIST = [1]
def list = LIST
puts twice(list, list).bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
