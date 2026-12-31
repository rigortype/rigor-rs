# oracle-id: mut-soundness-matrix/opaque-send-block
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: opaque-mutation
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
xs = [1]
xs.send(:map!) { "s" }
puts xs.last.bytesize
dump_type(xs.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
