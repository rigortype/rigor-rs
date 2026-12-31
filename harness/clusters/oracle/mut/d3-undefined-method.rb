# oracle-id: mut-soundness-matrix/d3-undefined-method
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@2
# oracle-from: 3541
# oracle-group: defect
# oracle-ruby-prelude: witness-only (not included)
require "rigor/testing"
include Rigor::Testing
h = { a: 1 }
h.deep_stringify_keys!
puts(h[:a] ? "sym" : "str")
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
