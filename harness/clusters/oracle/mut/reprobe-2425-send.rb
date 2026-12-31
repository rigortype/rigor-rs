# oracle-id: mut-soundness-matrix/reprobe-2425-send
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2425
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
g = [1]
g.send(:<<, "s")
puts g.last.bytesize
dump_type(g.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
