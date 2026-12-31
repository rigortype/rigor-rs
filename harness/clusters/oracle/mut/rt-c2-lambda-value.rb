# oracle-id: mut-soundness-matrix/rt-c2-lambda-value
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
d = [1]
f = -> { d }
f.call << "s"
puts d.last.bytesize
dump_type(d.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
