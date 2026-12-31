# oracle-id: mut-soundness-matrix/open-2494-ivar-argument
# oracle-state: stale(#2494)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 2494
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Filler2
  def append_to(s) = s << "x"
end
class Holder
  def run(o)
    @t = +""
    o.append_to(@t)
    puts "filled" if @t.length > 0
  end
end
Holder.new.run(Filler2.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
