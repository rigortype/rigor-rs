# oracle-id: mut-soundness-matrix/d3-project-def-on-core
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3541
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
class Hash
  def frob! = clear
end
h = { a: true }
h.frob!
puts(h[:a] ? "kept" : "cleared")
dump_type(h[:a])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
