# oracle-id: mut-soundness-matrix/i7-define-singleton-method
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: i7
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
a = [1]
a.define_singleton_method(:first) { push("s"); self[0] }
a.first
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
