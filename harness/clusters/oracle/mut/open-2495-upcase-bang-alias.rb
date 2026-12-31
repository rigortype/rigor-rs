# oracle-id: mut-soundness-matrix/open-2495-upcase-bang-alias
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 2495
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = "abc"
b = a
b.upcase!
puts "up" if a == "ABC"
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
