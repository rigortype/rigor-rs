# oracle-id: mut-soundness-matrix/opaque-method-kept
# oracle-state: stale(#2703)
# oracle-fires: call.undefined-method@4
# oracle-from: opaque-mutation, 3351
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
xs = [1]
m = xs.method(:push)
m.call("s")
puts xs.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
