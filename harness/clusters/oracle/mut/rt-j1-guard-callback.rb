# oracle-id: mut-soundness-matrix/rt-j1-guard-callback
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Q
  def initialize = (@items = ARGV + ["a"])
  def drain = @items.clear
  def run(cb)
    xs = @items
    return if xs.empty?
    cb.call
    puts "emptied" if xs.size == 0
  end
end
q = Q.new
q.run(-> { q.drain })
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
