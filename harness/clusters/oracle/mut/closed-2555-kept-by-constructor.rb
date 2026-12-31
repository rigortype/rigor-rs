# oracle-id: mut-soundness-matrix/closed-2555-kept-by-constructor
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 2555
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
class Box
  def initialize(xs) = (@xs = xs)
  def add = @xs << "s"
end
a = Array.new(1, 0)
Box.new(a).add
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
