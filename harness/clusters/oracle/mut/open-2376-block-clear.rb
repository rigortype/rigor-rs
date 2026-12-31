# oracle-id: mut-soundness-matrix/open-2376-block-clear
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array"]
# oracle-from: 2376
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def bclear(acc) = 1.times { acc.clear }
acc = [7, 9]
bclear(acc)
puts(acc.empty? ? :empty : acc.fetch(0).upcase)
dump_type(acc.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
