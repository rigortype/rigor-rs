# oracle-id: mut-soundness-matrix/reprobe-1285-lambda-clear
# oracle-state: sound
# oracle-dumps: ["Array[Integer]"]
# oracle-from: 1285
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
y = [1]
g = -> { y.clear }
g.call
puts "one" if y.size == 1
dump_type(y.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
