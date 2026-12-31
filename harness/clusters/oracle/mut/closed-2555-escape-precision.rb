# oracle-id: mut-soundness-matrix/closed-2555-escape-precision
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2555, 2613
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def log(x) = x.size
a = Array.new(2, 0)
a << "s"
log(a)
puts a.last.upcase
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
