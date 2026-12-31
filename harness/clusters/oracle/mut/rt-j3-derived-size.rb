# oracle-id: mut-soundness-matrix/rt-j3-derived-size
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@9
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Q2
  def initialize = (@items = ARGV + ["a"])
  def drain = @items.clear
  def run(cb)
    xs = @items
    return if xs.empty?
    cb.call
    n = xs.size
    puts "emptied" if n == 0
  end
end
q = Q2.new
q.run(-> { q.drain })
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
