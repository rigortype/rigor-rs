# oracle-id: mut-soundness-matrix/rt-d1-each-with-index
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
a = [1]
b = a.each_with_index { }
b << "s"
dump_type(a.dup)
puts a.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
