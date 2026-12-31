# oracle-id: mut-soundness-matrix/floor-4016-derived-succ-twin
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = [1, 2]
a.map!(&:to_s)
puts a.first.succ.upcase
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
