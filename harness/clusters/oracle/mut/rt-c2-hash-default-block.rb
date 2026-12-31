# oracle-id: mut-soundness-matrix/rt-c2-hash-default-block
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
d = [1]
Hash.new { d }[:k] << "s"
puts d.last.bytesize
dump_type(d.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
