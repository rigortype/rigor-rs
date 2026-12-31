# oracle-id: mut-soundness-matrix/open-2374-callee-in-iterator
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array"]
# oracle-from: 2374
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def compile!(temple) = temple << "s"
temple = [1]
[:k].each { compile!(temple) }
puts temple.last.bytesize
dump_type(temple.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
