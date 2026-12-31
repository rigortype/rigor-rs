# oracle-id: mut-soundness-matrix/closed-2555-prepended-override
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 2555
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
module Grow
  def size = (self << "s"; super)
end
Array.prepend(Grow)
a = Array.new(1, 0)
a.size
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
