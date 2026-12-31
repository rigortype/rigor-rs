# oracle-id: mut-soundness-matrix/rt-g2-tap-other-slot
# oracle-state: withheld(unique-borrow-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: red-team, 3534
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def twice(x, y)
  y << "s"
  x.last
end
a = [1]
r = twice(
  a,
  a.tap { }
)
puts r.bytesize
dump_type(r)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
