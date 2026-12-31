# oracle-id: mut-soundness-matrix/open-2376-callee-lambda
# oracle-state: stale(#2376)
# oracle-fires: call.undefined-method@7
# oracle-from: 2376
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def lset(acc)
  l = -> { acc[0] = "x" }
  l.call
end
acc = [7]
lset(acc)
puts acc[0].upcase
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
