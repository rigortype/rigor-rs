# oracle-id: mut-soundness-matrix/rt-h1-forward-all
# oracle-state: stale(#2700)
# oracle-fires: call.undefined-method@5
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def add(items) = items << "s"
def fwd(...) = add(...)
a = [1]
fwd(a)
puts a.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
