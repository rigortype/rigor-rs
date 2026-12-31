# oracle-id: mut-soundness-matrix/reprobe-1285-callee-clear
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array"]
# oracle-from: 1285
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
def drain(a) = a.clear
a = [1]
drain(a)
puts "one" if a.size == 1
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
