# oracle-id: mut-soundness-matrix/open-1298-mixed-seed
# oracle-state: stale(#1298)
# oracle-dumps: ["Hash"]
# oracle-from: 1298
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
x = ARGV.empty? ? [1] : { a: 1 }
pr = -> { x << 2 if x.is_a?(Array) }
pr.call
dump_type(x.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
