# oracle-id: mut-soundness-matrix/closed-2555-set-merge-self
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 2555
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
require "set"
s = Set[1]
t = s.merge([2])
t << "s"
puts s.to_a.last.bytesize
dump_type(s.size)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
