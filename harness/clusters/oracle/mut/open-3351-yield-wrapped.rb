# oracle-id: mut-soundness-matrix/open-3351-yield-wrapped
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@5
# oracle-from: 3351
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def m
  xs = ARGV + ["a"]
  return if xs.empty?
  yield [xs]
  puts "emptied" if xs.size == 0
end
m { |(a)| a.clear }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
