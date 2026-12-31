# oracle-id: mut-soundness-matrix/floor-4016-ivar-slot
# oracle-state: stale(#2494)
# oracle-fires: call.undefined-method@8
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_s)
end
class Holder
  def run(o)
    @list = [1, 2]
    o.record(@list)
    puts @list.first.upcase
  end
end
Holder.new.run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
