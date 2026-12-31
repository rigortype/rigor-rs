# oracle-id: mut-soundness-matrix/open-3109-slot-narrowing
# oracle-state: stale(#3109)
# oracle-dumps: ["Array[1]"]
# oracle-from: 3109
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
h = {}
h[:a] ||= [1]
h[:a] << 2
dump_type(h[:a])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
