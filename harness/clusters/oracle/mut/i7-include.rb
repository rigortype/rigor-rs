# oracle-id: mut-soundness-matrix/i7-include
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: i7
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
module Frob
  def frob! = clear
end
Hash.include(Frob)
h = { a: true }
h.frob!
puts(h[:a] ? "kept" : "cleared")
dump_type(h[:a])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
