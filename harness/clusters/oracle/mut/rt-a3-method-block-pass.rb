# oracle-id: mut-soundness-matrix/rt-a3-method-block-pass
# oracle-state: stale(#2703)
# oracle-fires: call.undefined-method@3
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
out = [1]
["s"].each(&out.method(:<<))
puts out.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
