# oracle-id: mut-soundness-matrix/opaque-send-computed
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: opaque-mutation
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m(name)
  xs = [1]
  xs.send(name, "s")
  puts xs.last.bytesize
  dump_type(xs.dup)
end
m(:push)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
