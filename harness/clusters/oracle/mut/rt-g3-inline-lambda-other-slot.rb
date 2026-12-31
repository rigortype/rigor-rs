# oracle-id: mut-soundness-matrix/rt-g3-inline-lambda-other-slot
# oracle-state: withheld(unique-borrow-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: red-team, 3534
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def call_with(x, f)
  f.call
  x.last
end
a = [1]
r = call_with(
  a,
  -> { a << "s" }
)
puts r.bytesize
dump_type(r)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
