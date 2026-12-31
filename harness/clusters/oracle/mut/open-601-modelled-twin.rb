# oracle-id: mut-soundness-matrix/open-601-modelled-twin
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 601
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
arr = [5]
arr << "a"
puts arr.last.upcase
dump_type(arr.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
