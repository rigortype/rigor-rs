# oracle-id: mut-soundness-matrix/open-3351-holder-closure
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@7
# oracle-from: 3351
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def m
  xs = ARGV + ["a"]
  ys = xs
  f = -> { ys.clear }
  return if xs.empty?
  f.call
  puts "emptied" if xs.size == 0
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
