# oracle-id: mut-soundness-matrix/i7-extend
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: i7, red-team
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
module Grow2
  def first = (self << "s"; self[0])
end
a = [1]
a.extend(Grow2)
a.first
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
