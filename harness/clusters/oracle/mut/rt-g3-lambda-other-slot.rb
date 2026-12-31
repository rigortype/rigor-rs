# oracle-id: mut-soundness-matrix/rt-g3-lambda-other-slot
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Array"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def call_with(x, f)
  f.call
  x.last
end
a = [1]
f = -> { a << "s" }
puts call_with(a, f).bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
