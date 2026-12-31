# oracle-id: mut-soundness-matrix/i7-computed-definer
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@4
# oracle-from: i7
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
name = "fr#{'ob'}!"
Hash.define_method(name) { clear }
h = { a: true }
h.frob!
puts(h[:a] ? "kept" : "cleared")
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
