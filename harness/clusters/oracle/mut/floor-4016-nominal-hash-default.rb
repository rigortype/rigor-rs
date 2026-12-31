# oracle-id: mut-soundness-matrix/floor-4016-nominal-hash-default
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@8
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(h) = h.transform_values!(&:to_s)
end
def run(o, k)
  h = Hash.new(0)
  h[k] += 1
  o.record(h)
  puts h[k].upcase
end
run(Rewriter.new, :a)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
