# oracle-id: mut-soundness-matrix/d3-refine-reader
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3541
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
module R
  refine Array do
    def first = (self << "s"; self[0])
  end
end
using R
a = [1]
a.first
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
