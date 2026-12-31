# oracle-id: mut-soundness-matrix/open-3331-modelled-twin
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Hash[Dynamic[top] | Symbol, Dynamic[top] | TrueClass]"]
# oracle-from: 3331
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
h = { a: true }
h[:a] = nil
puts 1 if h[:a]
dump_type(h.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
