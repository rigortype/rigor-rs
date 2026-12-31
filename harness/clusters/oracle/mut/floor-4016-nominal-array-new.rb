# oracle-id: mut-soundness-matrix/floor-4016-nominal-array-new
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@7
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_s)
end
def run(o, n)
  xs = Array.new(n) { |i| i }
  o.record(xs)
  puts xs.first.upcase
end
run(Rewriter.new, 2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
