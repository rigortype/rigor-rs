# oracle-id: mut-soundness-matrix/closed-3340-ivar-self-call
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array[Dynamic[top] | String]", "non-negative-int"]
# oracle-from: 3340
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
class Work
  def initialize = (@xs = ARGV + ["a"])
  def reset! = @xs.clear
  def run
    return if @xs.empty?
    reset!
    puts "emptied" if @xs.size == 0
    dump_type(@xs.dup)
    dump_type(@xs.size)
  end
end
Work.new.run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
