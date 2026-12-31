# oracle-id: mut-soundness-matrix/open-2697-each-value
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer]"]
# oracle-from: 2697
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
x = [1]
h = { k: x }
h.each_value { |v| v << "s" }
puts x.last.bytesize
dump_type(x.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
