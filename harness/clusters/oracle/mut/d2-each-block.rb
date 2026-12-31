# oracle-id: mut-soundness-matrix/d2-each-block
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 3540
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def each_block_alias
  a = [1]
  b = a.each { }
  b << "s"
  dump_type(a.dup)
  a.last.bytesize
end
puts each_block_alias
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
