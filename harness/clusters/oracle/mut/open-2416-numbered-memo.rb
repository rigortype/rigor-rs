# oracle-id: mut-soundness-matrix/open-2416-numbered-memo
# oracle-state: stale(#2416)
# oracle-dumps: ["{}"]
# oracle-from: 2416
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
h = [1].each_with_object({}) { _2[_1] = 1 }
dump_type(h)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
