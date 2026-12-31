# oracle-id: mut-soundness-matrix/rt-c1-kernel-array
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: red-team, 2703
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
d = [1]
Array(d) << "s"
puts d.last.bytesize
dump_type(d.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
