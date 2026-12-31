# oracle-id: mut-soundness-matrix/d2-product-block
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 3540
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def product_block_alias
  a = [1]
  b = a.product([2]) { }
  b << "s"
  dump_type(a.dup)
  a.last.bytesize
end
puts product_block_alias
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
