# oracle-id: mut-soundness-matrix/open-2669-returned-parameter-precision
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Hash"]
# oracle-from: 2669
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def ident(x) = x
options = { format: "text" }
ident(options)
dump_type(options.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
