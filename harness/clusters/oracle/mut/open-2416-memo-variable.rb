# oracle-id: mut-soundness-matrix/open-2416-memo-variable
# oracle-state: stale(#2416)
# oracle-dumps: ["{ z: :z }"]
# oracle-from: 2416
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
m = { z: :z }
[1].each_with_object(m) { |x, h| h[x] = 1 }
dump_type(m.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
