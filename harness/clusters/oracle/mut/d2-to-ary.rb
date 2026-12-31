# oracle-id: mut-soundness-matrix/d2-to-ary
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 3540
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def to_ary_alias
  a = [1]
  b = a.to_ary
  b << "s"
  dump_type(a.dup)
  a.last.bytesize
end
puts to_ary_alias
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
