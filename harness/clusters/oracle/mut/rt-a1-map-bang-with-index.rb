# oracle-id: mut-soundness-matrix/rt-a1-map-bang-with-index
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
a = [1]
a.map!.with_index { "s" }
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
