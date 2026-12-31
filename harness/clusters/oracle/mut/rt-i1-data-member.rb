# oracle-id: mut-soundness-matrix/rt-i1-data-member
# oracle-state: stale(#2498)
# oracle-fires: call.undefined-method@5
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
Pt = Data.define(:xs)
def poke(pt) = pt.xs << "s"
pt = Pt.new(xs: [1])
poke(pt)
puts pt.xs.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
