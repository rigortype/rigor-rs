# oracle-id: mut-soundness-matrix/open-2494-unknown-receiver-twin
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 2494
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = +""
a << "x"
puts "filled" if a.length > 0
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
