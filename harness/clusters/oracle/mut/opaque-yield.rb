# oracle-id: mut-soundness-matrix/opaque-yield
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: opaque-mutation
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m
  xs = [1]
  yield xs
  puts xs.last.bytesize
  dump_type(xs.dup)
end
m { |a| a << "s" }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
