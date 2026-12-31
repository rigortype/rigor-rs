# oracle-id: mut-soundness-matrix/rt-a2-to-enum
# oracle-state: stale(#2703)
# oracle-fires: call.undefined-method@3
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
a = [1]
a.to_enum(:map!).each { "s" }
puts a.last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
