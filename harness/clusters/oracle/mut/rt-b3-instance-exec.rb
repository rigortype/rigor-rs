# oracle-id: mut-soundness-matrix/rt-b3-instance-exec
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
a = [1]
a.instance_exec { push("s") }
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
