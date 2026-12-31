# oracle-id: mut-soundness-matrix/i7-singleton-class-prepend
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: i7, red-team
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
module Grow3
  def first = (self << "s"; super)
end
a = [1]
a.singleton_class.prepend(Grow3)
a.first
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
