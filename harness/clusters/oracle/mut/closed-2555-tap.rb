# oracle-id: mut-soundness-matrix/closed-2555-tap
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2555
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
a = Array.new(1, 0)
a.tap { |x| x << "s" }
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
