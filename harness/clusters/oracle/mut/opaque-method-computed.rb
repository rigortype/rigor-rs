# oracle-id: mut-soundness-matrix/opaque-method-computed
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: opaque-mutation
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m(name)
  xs = [1]
  xs.method(name).call("s")
  puts xs.last.bytesize
  dump_type(xs.dup)
end
m(:push)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
