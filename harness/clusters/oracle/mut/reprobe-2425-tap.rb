# oracle-id: mut-soundness-matrix/reprobe-2425-tap
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2425, red-team
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
g = [1]
g.tap { |x| x << "s" }
puts g.last.bytesize
dump_type(g.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
