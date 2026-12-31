# oracle-id: mut-soundness-matrix/opaque-block-value-over-literal
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@4
# oracle-from: opaque-mutation, 3351
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
blk = proc { |a| a << "s" }
xs = [1]
[xs].each(&blk)
puts xs.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
