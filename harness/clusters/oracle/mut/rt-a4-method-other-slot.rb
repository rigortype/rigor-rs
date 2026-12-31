# oracle-id: mut-soundness-matrix/rt-a4-method-other-slot
# oracle-state: withheld(unique-borrow-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: red-team, 3534
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def twice(x, m)
  m.call("s")
  x.last
end
a = [1]
r = twice(
  a,
  a.method(:<<)
)
puts r.bytesize
dump_type(r)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
