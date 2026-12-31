# oracle-id: mut-soundness-matrix/reprobe-1285-callee-slice
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 1285
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
def cut(s) = s.slice!(0)
d = +"ab"
cut(d)
puts "same" if d == "ab"
dump_type(d.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
