# oracle-id: mut-soundness-matrix/open-2376-send-index-write
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array"]
# oracle-from: 2376
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def bset(acc) = 2.times { |i| acc.send(:[]=, i, "x") }
acc = [7, 9]
bset(acc)
puts acc[0].upcase
dump_type(acc.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
