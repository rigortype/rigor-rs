# oracle-id: mut-soundness-matrix/rt-c3-break-value
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@4
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
a = [1]
b = [0].each { break a }
b << "s"
puts a.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
