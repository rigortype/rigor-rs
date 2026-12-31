# oracle-id: mut-soundness-matrix/open-3351-ivar-alias
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@7
# oracle-from: 3351
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class W
  def initialize = (@xs = ARGV + ["a"])
  def run
    return if @xs.empty?
    q = @xs
    q.clear
    puts "emptied" if @xs.size == 0
  end
end
W.new.run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
