# oracle-id: mut-soundness-matrix/rt-i3-interpolation
# oracle-state: sound
# oracle-dumps: ["\"ab\""]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
s = "ab"
t = "#{s}"
t << "c"
dump_type(s.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
