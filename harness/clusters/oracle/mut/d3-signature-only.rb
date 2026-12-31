# oracle-id: mut-soundness-matrix/d3-signature-only
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3541
# oracle-group: defect
# oracle-project: projects/d3-signature-only
# oracle-ruby-prelude: witness-only (not included)
require "rigor/testing"
include Rigor::Testing
h = { a: 1 }
h.stringify_keys!
puts(h[:a] ? "sym" : "str")
dump_type(h[:a])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
