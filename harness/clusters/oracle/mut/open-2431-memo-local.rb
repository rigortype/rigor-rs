# oracle-id: mut-soundness-matrix/open-2431-memo-local
# oracle-state: stale(#2431)
# oracle-fires: call.undefined-method@4
# oracle-from: 2431
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
acc = ARGV.dup
acc.clear
[1].each_with_object(acc) { |x, m| m << x }
acc.each { |v| puts v.fdiv(2) }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
