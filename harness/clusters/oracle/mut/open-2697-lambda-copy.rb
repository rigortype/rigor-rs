# oracle-id: mut-soundness-matrix/open-2697-lambda-copy
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2697
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = [1]
f = -> { b = a; b << "s" }
f.()
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
