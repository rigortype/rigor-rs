# oracle-id: mut-soundness-matrix/open-1008-callee-fills-hash
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Hash[Dynamic[top], Dynamic[top]]"]
# oracle-from: 1008
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def fill(r) = (r[:a] = 1)
def build
  r = {}
  fill(r)
  r
end
dump_type(build)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
