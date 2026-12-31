# oracle-id: mut-soundness-matrix/rt-c1-fetch-default
# oracle-state: stale(#2703)
# oracle-fires: call.undefined-method@3
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
d = [1]
{}.fetch(:k, d) << "s"
puts d.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
