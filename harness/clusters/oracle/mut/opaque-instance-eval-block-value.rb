# oracle-id: mut-soundness-matrix/opaque-instance-eval-block-value
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: opaque-mutation
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
blk = proc { push("s") }
xs = [1]
xs.instance_eval(&blk)
puts xs.last.bytesize
dump_type(xs.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
