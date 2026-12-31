# oracle-id: mut-soundness-matrix/rt-i2-frozen-outer
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def poke_arr(x) = x[0] << 2
a = [[1]].freeze
poke_arr(a)
puts "one" if a[0].size == 1
dump_type(a[0].dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
