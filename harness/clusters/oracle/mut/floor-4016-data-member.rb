# oracle-id: mut-soundness-matrix/floor-4016-data-member
# oracle-state: stale(#2498)
# oracle-fires: call.undefined-method@8
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_s)
end
Box = Data.define(:items)
def run(o)
  box = Box.new(items: [1, 2])
  o.record(box.items)
  puts box.items.first.upcase
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
