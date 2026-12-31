# oracle-id: mut-soundness-matrix/rt-b4-inject-memo
# oracle-state: stale(#2431)
# oracle-fires: call.undefined-method@3
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
acc = [1]
["s"].inject(acc) { |m, x| m << x }
puts acc.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
