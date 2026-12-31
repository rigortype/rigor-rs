# oracle-id: mut-soundness-matrix/d2-to-hash
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]"]
# oracle-from: 3540
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
def to_hash_alias
  h = { a: 1 }
  g = h.to_hash
  g[:a] = "s"
  dump_type(h.dup)
  h[:a].bytesize
end
puts to_hash_alias
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
